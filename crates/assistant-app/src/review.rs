//! Reviewing looked-up books before export: a list of the books, and for
//! each, every value with where it came from and how sure the lookup was,
//! for the owner to accept, edit, or leave out. Pages and URLs are shown
//! as text; the app never opens them.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use assistant_core::copies;
use assistant_core::lookup::{
    CATALOG_COPY, COVER_PHOTO, Detail, Draft, Entry, FIELDS, Identity, KNOWLEDGE, Kind, Source,
    Value, spec,
};
use assistant_core::model::{Category, Confidence, Distribution, Grade, GradeType, Role};
use assistant_core::results::ReviewBook;

use crate::format::shown_cover_date;
use crate::i18n::{gettext, gettext_f};
use crate::photos;

/// The size of a book's thumbnail in the list.
const THUMBNAIL: i32 = 96;
/// The longest edge of a photo on a book's page.
const PHOTO_EDGE: u32 = 640;

/// One of a book's lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum List {
    Credits,
    Characters,
    Teams,
    Arcs,
}

/// What the owner did on the review pages.
#[derive(Debug)]
pub enum ReviewMsg {
    Open(usize),
    Include(usize, bool),
    /// The owner has looked the book over, or wants to again.
    Reviewed(usize, bool),
    AcceptValue(usize, &'static str, bool),
    AcceptEntry(usize, List, usize, bool),
    Edit(usize, &'static str),
    Discard(usize),
    /// Look the book up again as the candidate the owner picked.
    Choose(usize, usize),
    /// The grade the owner typed for their copy, as typed.
    Grade(usize, String),
    GradedBy(usize, Option<GradeType>),
    Certificate(usize, String),
    /// Whether the book keeps its issue facts apart from other copies of
    /// what the lookups took for the same issue.
    Apart(usize, bool),
}

/// Who graded a copy, as MyLongboxDB offers the choice.
const GRADERS: [Option<GradeType>; 5] = [
    None,
    Some(GradeType::Raw),
    Some(GradeType::Cgc),
    Some(GradeType::Cbcs),
    Some(GradeType::Pgx),
];

fn grader_label(grader: Option<GradeType>) -> String {
    match grader {
        None => gettext("Not graded"),
        Some(GradeType::Raw) => gettext("My own estimate"),
        Some(GradeType::Cgc) => "CGC".into(),
        Some(GradeType::Cbcs) => "CBCS".into(),
        Some(GradeType::Pgx) => "PGX".into(),
    }
}

/// The owner's own copy: its grade, who graded it, and a grading
/// company's certificate number. These are the owner's, not the
/// lookup's, so they need no tick.
fn copy_group(index: usize, book: &ReviewBook, emit: &Emit) -> adw::PreferencesGroup {
    let g = group(&gettext("This Copy"));
    let copy = &book.copy;
    let grade = adw::EntryRow::builder()
        .title(gettext("Grade (0.5 to 10.0)"))
        .text(copy.grade.map(|g| g.to_string()).unwrap_or_default())
        .build();
    // Kept as it is typed, once it reads as a grade, so nothing typed is
    // lost by moving on; Enter says why one that does not read is not.
    {
        let emit = emit.clone();
        grade.connect_changed(move |row| {
            let text = row.text();
            if text.trim().is_empty() || Grade::parse(&text).is_some() {
                row.remove_css_class("error");
                emit(ReviewMsg::Grade(index, text.to_string()));
            } else {
                row.add_css_class("error");
            }
        });
    }
    {
        let emit = emit.clone();
        grade.connect_entry_activated(move |row| {
            emit(ReviewMsg::Grade(index, row.text().to_string()));
        });
    }
    let names: Vec<String> = GRADERS.iter().map(|g| grader_label(*g)).collect();
    let graded_by = adw::ComboRow::builder()
        .title(gettext("Graded By"))
        .model(&gtk::StringList::new(
            &names.iter().map(String::as_str).collect::<Vec<_>>(),
        ))
        .selected(
            GRADERS
                .iter()
                .position(|g| *g == copy.grade_type)
                .unwrap_or(0) as u32,
        )
        .build();
    let cert = adw::EntryRow::builder()
        .title(gettext("Certificate Number"))
        .text(&copy.cert_number)
        .sensitive(copy.grade_type.is_some_and(GradeType::is_company))
        .build();
    {
        let emit = emit.clone();
        let cert = cert.clone();
        graded_by.connect_selected_notify(move |row| {
            let grader = GRADERS.get(row.selected() as usize).copied().flatten();
            // Only a grading company issues a certificate.
            cert.set_sensitive(grader.is_some_and(GradeType::is_company));
            emit(ReviewMsg::GradedBy(index, grader));
        });
    }
    {
        let emit = emit.clone();
        cert.connect_changed(move |row| {
            emit(ReviewMsg::Certificate(index, row.text().to_string()));
        });
    }
    g.add(&grade);
    g.add(&graded_by);
    g.add(&cert);
    g
}

type Emit = Rc<dyn Fn(ReviewMsg)>;

fn role_label(role: Role) -> String {
    match role {
        Role::Writer => gettext("Writer"),
        Role::Artist => gettext("Artist"),
        Role::Penciller => gettext("Penciller"),
        Role::Inker => gettext("Inker"),
        Role::Colorist => gettext("Colorist"),
        Role::Letterer => gettext("Letterer"),
        Role::CoverArtist => gettext("Cover artist"),
        Role::Editor => gettext("Editor"),
        Role::Article => gettext("Article"),
        Role::Interview => gettext("Interview"),
    }
}

/// What a field's edit window says about it: the form it takes, where
/// that is not plain, in a line.
pub fn field_help(key: &str) -> String {
    match key {
        "series" => gettext("Without its start year or volume, and without a leading The."),
        "start_year" => gettext("The year of the series' first issue, such as 1963."),
        "issue_number" => gettext("Such as 300 or 1/2, or nn for a book with no number."),
        "volume" => gettext("Only where the publisher numbers the series as a volume."),
        "publisher" => gettext("Such as Marvel Comics or DC."),
        "imprint" => gettext("Such as Vertigo or Epic."),
        "category" => gettext("comic, magazine, or collected."),
        "magazine_format" => gettext("standard, treasury, or digest."),
        "black_and_white" => gettext("yes or no."),
        "known_issue_count" => gettext("Only for a series that has ended."),
        "legacy_number" => gettext("Only where the publisher printed one."),
        "story_title" => gettext("The main story's title, as printed."),
        "cover_date" => gettext("Such as Apr 1990, or just the year."),
        "release_date" => gettext("Such as 1990-02-13."),
        "page_count" => gettext("Including the covers."),
        "synopsis" => gettext("A few short sentences."),
        "key_issue" => gettext("yes or no."),
        "key_reason" => gettext("Such as: 1st appearance of Venom."),
        "cover_price" => gettext("In US dollars, such as 1.50."),
        "canadian_cover_price" => gettext("In Canadian dollars, such as 2.00."),
        "isbn" => gettext("The 13-digit ISBN."),
        "binding" => gettext("hardcover, softcover, or oversized_hardcover."),
        "collects" => gettext("Such as: Watchmen (1986) 1-12."),
        "variant" => gettext(
            "Such as Okazaki cover, Facsimile, or KRS Comics exclusive. Blank for the standard cover.",
        ),
        "variant_cover_artists" => gettext("Separate names with semicolons."),
        "printing" => gettext("1 for the first printing, 2 for the second."),
        "distribution" => gettext("direct or newsstand."),
        "published" => gettext("When this printing came out, such as 1992-06."),
        "barcode" => gettext("Every digit, add-on included."),
        _ => String::new(),
    }
}

/// A value as the review page shows it.
pub fn shown_value(key: &str, text: &str) -> String {
    match key {
        "cover_date" => shown_cover_date(text),
        _ => text.to_owned(),
    }
}

/// Whether a field is shown when blank. The app looks up comic books so
/// far, so the fields only magazines and collected editions have are
/// left out; one the lookup filled in is still shown.
fn offered(key: &str) -> bool {
    !matches!(
        key,
        "category" | "magazine_format" | "black_and_white" | "isbn" | "binding" | "collects"
    )
}

fn confidence_label(c: Confidence) -> String {
    match c {
        Confidence::High => gettext("Sure"),
        Confidence::Medium => gettext("Fairly sure"),
        Confidence::Low => gettext("Unsure"),
    }
}

/// How sure the lookup was of a value, as a coloured word beside it, so
/// it can be seen at a glance down the page.
fn confidence_badge(c: Confidence) -> gtk::Label {
    let colour = match c {
        Confidence::High => "success",
        Confidence::Medium => "warning",
        Confidence::Low => "error",
    };
    gtk::Label::builder()
        .label(confidence_label(c))
        .valign(gtk::Align::Center)
        .tooltip_text(gettext("How sure the lookup is"))
        .css_classes(["caption-heading", colour])
        .build()
}

/// A page's site, from its address, for showing where a value came from.
fn site(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    rest.split(['/', '?', '#']).next().unwrap_or(rest)
}

/// Where a value came from, in a line or two. How sure the lookup was
/// is shown beside it, by [`confidence_badge`].
fn provenance(source: Option<usize>, sources: &[Source], note: &str) -> String {
    let mut lines = Vec::new();
    match source.and_then(|i| sources.get(i)) {
        Some(s) if s.url == COVER_PHOTO => {
            lines.push(gettext("From your cover photo"));
            if !s.cited_text.is_empty() {
                lines.push(format!("\u{201c}{}\u{201d}", s.cited_text));
            }
        }
        Some(s) if s.url == KNOWLEDGE => {
            lines.push(gettext("From Claude's knowledge, not a page"));
        }
        // The record runs to many lines; the sources list shows it whole.
        Some(s) if s.url == CATALOG_COPY => {
            lines.push(gettext("From your copy of the Grand Comics Database"));
        }
        Some(s) => {
            lines.push(gettext_f("From {site}", &[("site", site(&s.url))]));
            if !s.cited_text.is_empty() {
                lines.push(format!("\u{201c}{}\u{201d}", s.cited_text));
            }
        }
        None => lines.push(gettext("Your own value")),
    }
    if !note.is_empty() {
        lines.push(note.to_owned());
    }
    lines.join("\n")
}

fn group(title: &str) -> adw::PreferencesGroup {
    adw::PreferencesGroup::builder().title(title).build()
}

fn plain_row(title: &str, subtitle: &str) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(title)
        .subtitle(subtitle)
        .subtitle_lines(6)
        .build();
    row.set_use_markup(false);
    row
}

/// A row with a tick for accepting what it shows, and how sure the
/// lookup was of it when it came from the lookup.
fn accept_row(
    title: &str,
    subtitle: &str,
    confidence: Option<Confidence>,
    accepted: bool,
    on_toggle: impl Fn(bool) + 'static,
) -> adw::ActionRow {
    let row = plain_row(title, subtitle);
    if let Some(confidence) = confidence {
        row.add_suffix(&confidence_badge(confidence));
    }
    let check = gtk::CheckButton::builder()
        .active(accepted)
        .valign(gtk::Align::Center)
        .tooltip_text(gettext("Include in the export"))
        .build();
    let flag = gtk::Label::builder()
        .label(gettext("To look at"))
        .valign(gtk::Align::Center)
        .css_classes(["caption", "warning"])
        .visible(!accepted)
        .build();
    {
        let flag = flag.clone();
        check.connect_toggled(move |c| {
            flag.set_visible(!c.is_active());
            on_toggle(c.is_active());
        });
    }
    row.add_prefix(&check);
    row.add_suffix(&flag);
    row
}

fn value_row(
    index: usize,
    value: &Value,
    label: &str,
    sources: &[Source],
    emit: &Emit,
) -> adw::ActionRow {
    let key = value.key;
    let row = {
        let emit = emit.clone();
        accept_row(
            label,
            &format!(
                "{}\n{}",
                shown_value(key, &value.text),
                provenance(value.source, sources, &value.note)
            ),
            value.source.map(|_| value.confidence),
            value.accepted,
            move |on| emit(ReviewMsg::AcceptValue(index, key, on)),
        )
    };
    // Notes are a few sentences, shown whole.
    if spec(key).is_some_and(|f| f.kind == Kind::LongText) {
        row.set_subtitle_lines(0);
    }
    row.add_suffix(&edit_button(index, key, emit));
    row
}

fn edit_button(index: usize, key: &'static str, emit: &Emit) -> gtk::Button {
    let button = gtk::Button::builder()
        .icon_name("document-edit-symbolic")
        .valign(gtk::Align::Center)
        .tooltip_text(gettext("Edit"))
        .css_classes(["flat"])
        .build();
    let emit = emit.clone();
    button.connect_clicked(move |_| emit(ReviewMsg::Edit(index, key)));
    button
}

fn entry_rows(
    index: usize,
    list: List,
    entries: &[Entry],
    sources: &[Source],
    emit: &Emit,
) -> Vec<adw::ActionRow> {
    entries
        .iter()
        .enumerate()
        .map(|(n, e)| {
            let detail = match e.detail {
                Detail::Role(role) => role_label(role),
                Detail::FirstAppearance(true) => gettext("First appearance"),
                Detail::FirstAppearance(false) => String::new(),
                Detail::Part(Some(part)) => {
                    gettext_f("Part {part}", &[("part", &part.to_string())])
                }
                Detail::Part(None) => String::new(),
            };
            let source = provenance(e.source, sources, &e.note);
            let subtitle = if detail.is_empty() {
                source
            } else {
                format!("{detail}\n{source}")
            };
            let emit = emit.clone();
            let confidence = e.source.map(|_| e.confidence);
            accept_row(&e.name, &subtitle, confidence, e.accepted, move |on| {
                emit(ReviewMsg::AcceptEntry(index, list, n, on));
            })
        })
        .collect()
}

/// A book's state, in a few words, for the list.
pub fn status(book: &ReviewBook) -> String {
    match &book.draft.identity {
        Identity::Identified => match book.draft.unaccepted() {
            0 => gettext("Ready"),
            n => gettext_f("{n} to look at", &[("n", &n.to_string())]),
        },
        Identity::Ambiguous(_) => gettext("Which series? Pick one"),
        Identity::NotFound => gettext("No matching issue found"),
        Identity::NoSources => gettext("No reliable sources found"),
    }
}

/// Which edition a copy is, to tell copies of one issue apart.
fn edition_label(book: &ReviewBook) -> String {
    let text = |key: &str| book.draft.value(key).map_or("", |v| v.text.as_str());
    let mut parts = vec![match text("variant") {
        "" => gettext("Standard cover"),
        variant => variant.to_owned(),
    }];
    match text("printing") {
        "" | "1" => {}
        n => parts.push(gettext_f("printing {n}", &[("n", n)])),
    }
    match Distribution::from_code(text("distribution")) {
        Some(Distribution::Direct) => parts.push(gettext("direct")),
        Some(Distribution::Newsstand) => parts.push(gettext("newsstand")),
        None => {}
    }
    parts.join(", ")
}

/// A row saying what MyLongboxDB's import will do that the page does
/// not otherwise show.
fn notice_row(title: &str, body: &str) -> adw::ActionRow {
    let row = plain_row(title, body);
    row.set_subtitle_lines(0);
    row.add_prefix(
        &gtk::Image::builder()
            .icon_name("dialog-warning-symbolic")
            .css_classes(["warning"])
            .build(),
    );
    row
}

/// What MyLongboxDB will join this copy with on import, where the owner
/// may not mean it to: a copy kept apart that is still the same series
/// and number, and copies told apart only by a variant that is not
/// ticked.
fn joined_rows(joined: copies::Joined) -> Vec<adw::ActionRow> {
    let mut rows = Vec::new();
    if joined.issue > 0 {
        let how =
            gettext("To keep them apart, correct this copy's series, start year, or issue number.");
        let what = if joined.issue == 1 {
            gettext(
                "MyLongboxDB keeps one issue for a series and number, so on import this \
                 copy's details and another copy's are merged, though one is kept apart here.",
            )
        } else {
            gettext_f(
                "MyLongboxDB keeps one issue for a series and number, so on import this \
                 copy's details and those of {count} other copies are merged, though they \
                 are kept apart here.",
                &[("count", &joined.issue.to_string())],
            )
        };
        rows.push(notice_row(
            &gettext("Still One Issue in MyLongboxDB"),
            &format!("{what} {how}"),
        ));
    }
    if joined.edition > 0 {
        let how = gettext(
            "MyLongboxDB files such copies as one edition unless their barcodes, prices, \
             or cover artists differ. If their covers differ, tick or edit each one's variant.",
        );
        let what = if joined.edition == 1 {
            gettext(
                "A variant that is not ticked is left out, so this copy and another export \
                 with the same variant, printing, and distribution.",
            )
        } else {
            gettext_f(
                "A variant that is not ticked is left out, so this copy and {count} others \
                 export with the same variant, printing, and distribution.",
                &[("count", &joined.edition.to_string())],
            )
        };
        rows.push(notice_row(
            &gettext("Same Edition as Another Copy"),
            &format!("{what} {how}"),
        ));
    }
    rows
}

/// The other copies of the book's issue, and whether it shares the
/// issue's facts with them.
fn copies_group(
    index: usize,
    book: &ReviewBook,
    others: &[(usize, &ReviewBook)],
    joined: copies::Joined,
    emit: &Emit,
) -> adw::PreferencesGroup {
    let g = group(&gettext("Other Copies of This Issue"));
    let share = adw::SwitchRow::builder()
        .title(gettext("Share the Issue's Details"))
        .subtitle(gettext(
            "Copies of one issue have the same details; only their editions differ",
        ))
        .active(!book.apart)
        .build();
    {
        let emit = emit.clone();
        share.connect_active_notify(move |r| emit(ReviewMsg::Apart(index, !r.is_active())));
    }
    g.add(&share);
    for (n, other) in others {
        let row = plain_row(&edition_label(other), &status(other));
        row.set_activatable(true);
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        let (emit, n) = (emit.clone(), *n);
        row.connect_activated(move |_| emit(ReviewMsg::Open(n)));
        g.add(&row);
    }
    for row in joined_rows(joined) {
        g.add(&row);
    }
    g
}

/// A book's review page content.
fn book_content(
    index: usize,
    book: &ReviewBook,
    others: &[(usize, &ReviewBook)],
    joined: copies::Joined,
    emit: &Emit,
) -> gtk::Box {
    let draft: &Draft = &book.draft;
    let column = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(24)
        .build();
    let top = group("");
    if draft.identity == Identity::Identified {
        let include = adw::SwitchRow::builder()
            .title(gettext("Include in the export"))
            .active(book.included)
            .build();
        let emit = emit.clone();
        include.connect_active_notify(move |r| emit(ReviewMsg::Include(index, r.is_active())));
        top.add(&include);
    }
    let reviewed = gtk::CheckButton::builder()
        .active(book.reviewed)
        .valign(gtk::Align::Center)
        .build();
    let reviewed_row = adw::ActionRow::builder()
        .title(gettext("Reviewed"))
        .subtitle(gettext("Tick once you have looked this book over"))
        .activatable_widget(&reviewed)
        .build();
    reviewed_row.add_prefix(&reviewed);
    {
        let emit = emit.clone();
        reviewed.connect_toggled(move |c| emit(ReviewMsg::Reviewed(index, c.is_active())));
    }
    top.add(&reviewed_row);
    let discard = adw::ButtonRow::builder()
        .title(gettext("Discard This Book"))
        .build();
    // Added to the row's own classes, which make it a button's height.
    discard.add_css_class("destructive-action");
    {
        let emit = emit.clone();
        discard.connect_activated(move |_| emit(ReviewMsg::Discard(index)));
    }
    top.add(&discard);
    column.append(&top);

    // The owner's own photos, as they will go into the export.
    let shown: Vec<(String, gtk::Picture)> = [
        (gettext("Front cover"), &book.front),
        (gettext("Back cover"), &book.back),
    ]
    .into_iter()
    .filter_map(|(label, photo)| {
        let texture = photos::kept(&photo.as_ref()?.jpeg, PHOTO_EDGE)?;
        let picture = gtk::Picture::builder()
            .paintable(&texture)
            .content_fit(gtk::ContentFit::Contain)
            .height_request(320)
            .hexpand(true)
            .alternative_text(&label)
            .build();
        Some((label, picture))
    })
    .collect();
    if !shown.is_empty() {
        let group = group(&gettext("Your Photos"));
        let pictures = gtk::Box::builder().spacing(12).homogeneous(true).build();
        for (label, picture) in shown {
            let side = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(6)
                .build();
            side.append(&picture);
            side.append(
                &gtk::Label::builder()
                    .label(&label)
                    .css_classes(["caption", "dim-label"])
                    .build(),
            );
            pictures.append(&side);
        }
        group.add(&pictures);
        column.append(&group);
    }

    match &draft.identity {
        Identity::Identified => {
            if !others.is_empty() || book.apart || joined.any() {
                column.append(&copies_group(index, book, others, joined, emit));
            }
            let details = group(&gettext("Details"));
            details.set_description(Some(&if others.is_empty() {
                gettext("Ticked values go into the export; unticked ones are left out.")
            } else {
                gettext(
                    "Ticked values go into the export; unticked ones are left out. \
                     These are the issue's, so ticking or editing one here does the \
                     same for the other copies.",
                )
            }));
            let edition = group(&gettext("This Copy's Edition"));
            edition.set_description(Some(&gettext(
                "This copy's own: which cover and printing it is, and its prices and barcode.",
            )));
            let mut edition_rows = 0;
            for field in FIELDS {
                // Every book is a comic unless the lookup says otherwise.
                let filled = draft
                    .value(field.key)
                    .filter(|v| !v.text.is_empty() && !(v.key == "category" && v.text == "comic"));
                if let Some(value) = filled {
                    let row = value_row(index, value, &gettext(field.label), &draft.sources, emit);
                    if copies::shared(field.key) {
                        details.add(&row);
                    } else {
                        edition.add(&row);
                        edition_rows += 1;
                    }
                }
            }
            column.append(&details);
            for (title, list, entries) in [
                (gettext("Credits"), List::Credits, &draft.credits),
                (gettext("Characters"), List::Characters, &draft.characters),
                (gettext("Teams"), List::Teams, &draft.teams),
                (gettext("Story arcs"), List::Arcs, &draft.story_arcs),
            ] {
                if entries.is_empty() {
                    continue;
                }
                let g = group(&title);
                for row in entry_rows(index, list, entries, &draft.sources, emit) {
                    g.add(&row);
                }
                column.append(&g);
            }
            // The issue's facts above, this copy's own below.
            if edition_rows > 0 {
                column.append(&edition);
            }
            // A collected edition has a condition in MyLongboxDB, not a
            // grade, which the owner sets there.
            let collected = draft
                .value("category")
                .is_some_and(|v| v.accepted && v.text == Category::CollectedEdition.code());
            if !collected {
                column.append(&copy_group(index, book, emit));
            }
            let blanks = group("");
            let expander = adw::ExpanderRow::builder()
                .title(gettext("Blank fields"))
                .subtitle(gettext("Left blank by the lookup; you can fill them in"))
                .build();
            for field in FIELDS.iter().filter(|f| f.from_text && offered(f.key)) {
                let value = draft.value(field.key);
                if value.is_some_and(|v| !v.text.is_empty()) {
                    continue;
                }
                let note = value.map_or("", |v| v.note.as_str());
                let row = plain_row(&gettext(field.label), note);
                row.add_suffix(&edit_button(index, field.key, emit));
                expander.add_row(&row);
            }
            blanks.add(&expander);
            column.append(&blanks);
        }
        Identity::Ambiguous(candidates) => {
            let g = group(&gettext("Which Series Did You Mean?"));
            g.set_description(Some(&gettext(
                "Picking one looks the book up again as that series, at the usual cost.",
            )));
            for (n, c) in candidates.iter().enumerate() {
                let mut title = c.series.clone();
                if let Some(year) = c.start_year {
                    title.push_str(&format!(" ({year})"));
                }
                if let Some(volume) = c.volume {
                    title.push_str(&format!(" Vol. {volume}"));
                }
                let subtitle = [c.publisher.as_str(), c.why.as_str()]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" — ");
                let row = plain_row(&title, &subtitle);
                let pick = gtk::Button::builder()
                    .label(gettext("Look Up This One"))
                    .valign(gtk::Align::Center)
                    .build();
                let emit = emit.clone();
                pick.connect_clicked(move |_| emit(ReviewMsg::Choose(index, n)));
                row.add_suffix(&pick);
                g.add(&row);
            }
            column.append(&g);
        }
        Identity::NotFound | Identity::NoSources => {
            let g = group(&status(book));
            g.set_description(Some(&gettext(
                "Check the line's series and number, or look it up again later.",
            )));
            column.append(&g);
        }
    }

    if !draft.sources.is_empty() {
        let g = group("");
        let expander = adw::ExpanderRow::builder()
            .title(gettext("Sources"))
            .subtitle(gettext("The pages the lookup cited, shown as text"))
            .build();
        for s in draft.sources.iter().filter(|s| s.url != KNOWLEDGE) {
            if s.url == CATALOG_COPY {
                let row = plain_row(
                    &s.title,
                    &format!(
                        "{}\n{}",
                        gettext("Data from the Grand Comics Database, CC BY-SA 4.0"),
                        s.cited_text
                    ),
                );
                row.set_subtitle_lines(0);
                expander.add_row(&row);
                continue;
            }
            expander.add_row(&plain_row(
                &s.title,
                &format!("{}\n{}", s.url, s.cited_text),
            ));
        }
        g.add(&expander);
        column.append(&g);
    }
    if !draft.research.is_empty() {
        let g = group("");
        let expander = adw::ExpanderRow::builder()
            .title(gettext("Research notes"))
            .build();
        let label = gtk::Label::builder()
            .label(&draft.research)
            .wrap(true)
            .xalign(0.0)
            .selectable(true)
            .margin_top(12)
            .margin_bottom(12)
            .margin_start(12)
            .margin_end(12)
            .build();
        expander.add_row(&label);
        g.add(&expander);
        column.append(&g);
    }
    column
}

fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(
            &adw::Clamp::builder()
                .maximum_size(720)
                .margin_top(24)
                .margin_bottom(24)
                .margin_start(12)
                .margin_end(12)
                .child(child)
                .build(),
        )
        .build()
}

pub struct ReviewPage {
    pub root: adw::NavigationView,
    list: gtk::ListBox,
    summary: gtk::Label,
    pub export: gtk::Button,
    pub add_books: gtk::Button,
    emit: Emit,
    /// The book whose page is open, if one is.
    open: Rc<Cell<Option<usize>>>,
    /// Thumbnails already made, by the name their photo is kept by.
    thumbnails: RefCell<HashMap<String, Option<gtk::gdk::Texture>>>,
}

impl ReviewPage {
    pub fn new(menu: &gtk::MenuButton, emit: impl Fn(ReviewMsg) + 'static) -> Self {
        let summary = gtk::Label::builder()
            .wrap(true)
            .xalign(0.0)
            .css_classes(["heading"])
            .build();
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        let column = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(18)
            .build();
        column.append(&summary);
        column.append(&list);
        let export = gtk::Button::builder()
            .label(gettext("_Export…"))
            .use_underline(true)
            .css_classes(["suggested-action"])
            .build();
        let add_books = gtk::Button::builder()
            .label(gettext("_Add Books"))
            .use_underline(true)
            .build();
        let header = adw::HeaderBar::new();
        header.pack_start(&add_books);
        header.pack_end(menu);
        header.pack_end(&export);
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&scrolled(&column)));
        let root = adw::NavigationView::new();
        root.add(&adw::NavigationPage::with_tag(
            &toolbar,
            &gettext("Review"),
            "list",
        ));
        Self {
            root,
            list,
            summary,
            export,
            add_books,
            emit: Rc::new(emit),
            open: Rc::new(Cell::new(None)),
            thumbnails: RefCell::new(HashMap::new()),
        }
    }

    /// Shows the list of books as they now stand.
    pub fn show_list(&self, books: &[ReviewBook]) {
        while let Some(row) = self.list.first_child() {
            self.list.remove(&row);
        }
        // Thumbnails of books no longer here are not kept.
        self.thumbnails.borrow_mut().retain(|name, _| {
            books
                .iter()
                .any(|b| b.front.as_ref().is_some_and(|p| p.name() == name))
        });
        for (index, book) in books.iter().enumerate() {
            let title = book.draft.query.to_string();
            // Copies of one issue are told apart by their editions.
            let repeated = books
                .iter()
                .filter(|b| b.draft.query.to_string() == title)
                .count()
                > 1;
            let subtitle = if repeated && book.draft.identity == Identity::Identified {
                format!("{} \u{2014} {}", edition_label(book), status(book))
            } else {
                status(book)
            };
            let row = adw::ActionRow::builder()
                .title(title)
                .subtitle(subtitle)
                .activatable(true)
                .build();
            row.set_use_markup(false);
            // Prefixes go in front of those already added, so the thumbnail,
            // added first, sits after the check box.
            if let Some(front) = &book.front {
                let texture = self
                    .thumbnails
                    .borrow_mut()
                    .entry(front.name().to_owned())
                    .or_insert_with(|| photos::kept(&front.jpeg, THUMBNAIL as u32 * 2))
                    .clone();
                let image = gtk::Image::builder()
                    .pixel_size(THUMBNAIL)
                    .margin_top(6)
                    .margin_bottom(6)
                    .build();
                image.set_paintable(texture.as_ref());
                row.add_prefix(&image);
            }
            if book.draft.identity == Identity::Identified {
                let include = gtk::CheckButton::builder()
                    .active(book.included)
                    .valign(gtk::Align::Center)
                    .tooltip_text(gettext("Include in the export"))
                    .build();
                let emit = self.emit.clone();
                include.connect_toggled(move |c| emit(ReviewMsg::Include(index, c.is_active())));
                row.add_prefix(&include);
            }
            if book.reviewed {
                row.add_suffix(
                    &gtk::Label::builder()
                        .label(gettext("Reviewed"))
                        .valign(gtk::Align::Center)
                        .css_classes(["caption-heading", "success"])
                        .build(),
                );
            }
            row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
            let emit = self.emit.clone();
            row.connect_activated(move |_| emit(ReviewMsg::Open(index)));
            self.list.append(&row);
        }
        let included = books.iter().filter(|b| b.included).count();
        let reviewed = books.iter().filter(|b| b.reviewed).count();
        let summary = if books.len() == 1 {
            gettext_f(
                "1 looked-up book, {included} included in the export, {reviewed} reviewed.",
                &[
                    ("included", &included.to_string()),
                    ("reviewed", &reviewed.to_string()),
                ],
            )
        } else {
            gettext_f(
                "{count} looked-up books, {included} included in the export, {reviewed} reviewed.",
                &[
                    ("count", &books.len().to_string()),
                    ("included", &included.to_string()),
                    ("reviewed", &reviewed.to_string()),
                ],
            )
        };
        self.summary.set_label(&summary);
        self.export.set_sensitive(included > 0);
    }

    /// Opens a book's page, in place of any book page already open.
    pub fn show_book(
        &self,
        index: usize,
        book: &ReviewBook,
        others: &[(usize, &ReviewBook)],
        joined: copies::Joined,
    ) {
        self.root.pop_to_tag("list");
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&adw::HeaderBar::new());
        toolbar.set_content(Some(&scrolled(&book_content(
            index, book, others, joined, &self.emit,
        ))));
        let page = adw::NavigationPage::with_tag(&toolbar, &book.draft.query.to_string(), "book");
        let open = self.open.clone();
        page.connect_hidden(move |_| open.set(None));
        self.root.push(&page);
        self.open.set(Some(index));
    }

    /// Shows a book's page again after a change, where the owner had
    /// scrolled to, so editing a value does not lose their place.
    pub fn refresh_book(
        &self,
        index: usize,
        book: &ReviewBook,
        others: &[(usize, &ReviewBook)],
        joined: copies::Joined,
    ) {
        let toolbar = self
            .root
            .find_page("book")
            .and_then(|p| p.child())
            .and_then(|c| c.downcast::<adw::ToolbarView>().ok());
        let (Some(toolbar), Some(open)) = (toolbar, self.open.get()) else {
            return self.show_book(index, book, others, joined);
        };
        if open != index {
            return self.show_book(index, book, others, joined);
        }
        let at = toolbar
            .content()
            .and_then(|c| c.downcast::<gtk::ScrolledWindow>().ok())
            .map_or(0.0, |s| s.vadjustment().value());
        let content = scrolled(&book_content(index, book, others, joined, &self.emit));
        // The new page grows as it is laid out, so its place is set once
        // its scroll range is large enough to hold it.
        let handler = Rc::new(RefCell::new(None));
        let id = content.vadjustment().connect_changed({
            let handler = handler.clone();
            move |adj| {
                if adj.upper() - adj.page_size() >= at {
                    if let Some(id) = handler.borrow_mut().take() {
                        adj.disconnect(id);
                    }
                    // Set during layout, the place would not be drawn.
                    let adj = adj.clone();
                    gtk::glib::idle_add_local_once(move || adj.set_value(at));
                }
            }
        });
        handler.replace(Some(id));
        toolbar.set_content(Some(&content));
    }

    /// Back to the list, closing any book page.
    pub fn close_book(&self) {
        self.root.pop_to_tag("list");
        self.open.set(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_s_site_is_its_host() {
        assert_eq!(site("https://www.comics.org/issue/123/"), "www.comics.org");
        assert_eq!(site("https://example.org?q=1"), "example.org");
        assert_eq!(site("example.org/x"), "example.org");
    }
}
