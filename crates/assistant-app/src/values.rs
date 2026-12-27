//! Valuing a collection: opening a MyLongboxDB export, choosing which
//! copies to price, running the lookups over as many sittings as it
//! takes, reviewing each range with what it rests on, keeping the table
//! of what signatures add, and saving the values file MyLongboxDB reads.
//!
//! Only what a price turns on is ever sent: the facts of an edition and
//! a copy's condition, a signer's name when the owner has one
//! researched, and the owner's own answer to a question a lookup asked.
//! Pages and addresses are shown as text; the app never opens them.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use adw::prelude::*;
use assistant_core::Date;
use assistant_core::cost::{Estimate, anthropic_price, dollars as cost_dollars};
use assistant_core::lookup::Spent;
use assistant_core::model::Confidence;
use assistant_core::money::{Picodollars, parse_cents};
use assistant_core::values::{
    self, Basis, Collection, CopyValue, Facts, MAX_ANSWER, PremiumKind, RunGroup, Scope, Signer,
    SignerOutcome, SignerSettings, SignerTable, State, Stopped, Tier, ValueEvent, ValueOptions,
    ValueRun, ValueSummary, copy_values, estimate_signer, research_signer, run_values, signers_of,
    write_detail, write_values,
};
use assistant_keys::{ApiKey, ApiKeys, KeyFileError, Passphrase};
use assistant_net::Client;
use assistant_net::anthropic::Anthropic;
use assistant_net::lookup::AnthropicLookup;
use gtk::{gio, glib};

use crate::app::{AppMsg, confirm_spend, error_text};
use crate::config::{self, Config, ProviderChoice};
use crate::i18n::{gettext, gettext_f};
use crate::session::Session;
use crate::unlock::open_key_file;

/// The folder the run and the signer table are kept in.
fn folder() -> PathBuf {
    glib::user_data_dir().join("values")
}

fn run_path() -> PathBuf {
    folder().join("run.json")
}

fn signers_path() -> PathBuf {
    folder().join("signers.json")
}

fn today() -> Date {
    glib::DateTime::now_local()
        .ok()
        .and_then(|now| {
            Date::new(
                u16::try_from(now.year()).ok()?,
                u8::try_from(now.month()).ok()?,
                u8::try_from(now.day_of_month()).ok()?,
            )
            .ok()
        })
        .unwrap_or(Date::MIN)
}

/// What needs the key: a sitting of the run, with the most it may cost
/// in dollars, or the research of one signer.
#[derive(Clone, Debug)]
pub enum Job {
    Sitting(Option<i64>),
    Signer(String),
}

pub enum ValuesMsg {
    Open,
    Picked(gio::File),
    Read(Result<Collection, String>),
    /// Put the opened export aside to pick another.
    Another,
    Scope,
    /// Ask to start a sitting: the first of a new run, or the next.
    Start,
    Confirmed(Job, Option<Passphrase>),
    Keys(Job, Result<ApiKeys, KeyFileError>),
    Event(ValueEvent),
    Done(ValueSummary),
    Stop,
    RetryFailed,
    Discard,
    Discarded,
    Review,
    Filter,
    OpenGroup(usize),
    Tick(usize, bool),
    AskRange(usize),
    Range(usize, Option<(i64, i64)>),
    AskAnswer(usize),
    Answer(usize, String),
    Again(usize),
    SignedAsSold(String, bool),
    SaveValues,
    SaveDetail,
    Saved(Result<String, String>),
    Signers,
    AskSigner(String),
    SignerFound(String, Result<SignerOutcome, String>, Spent),
    EditSigner(String),
    SignerSet(Box<Signer>),
    RemoveSigner(String),
}

impl ValuesMsg {
    /// The message's name only: some carry keys or passphrases.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Picked(_) => "Picked",
            Self::Read(_) => "Read",
            Self::Another => "Another",
            Self::Scope => "Scope",
            Self::Start => "Start",
            Self::Confirmed(..) => "Confirmed",
            Self::Keys(..) => "Keys",
            Self::Event(_) => "Event",
            Self::Done(_) => "Done",
            Self::Stop => "Stop",
            Self::RetryFailed => "RetryFailed",
            Self::Discard => "Discard",
            Self::Discarded => "Discarded",
            Self::Review => "Review",
            Self::Filter => "Filter",
            Self::OpenGroup(_) => "OpenGroup",
            Self::Tick(..) => "Tick",
            Self::AskRange(_) => "AskRange",
            Self::Range(..) => "Range",
            Self::AskAnswer(_) => "AskAnswer",
            Self::Answer(..) => "Answer",
            Self::Again(_) => "Again",
            Self::SignedAsSold(..) => "SignedAsSold",
            Self::SaveValues => "SaveValues",
            Self::SaveDetail => "SaveDetail",
            Self::Saved(_) => "Saved",
            Self::Signers => "Signers",
            Self::AskSigner(_) => "AskSigner",
            Self::SignerFound(..) => "SignerFound",
            Self::EditSigner(_) => "EditSigner",
            Self::SignerSet(_) => "SignerSet",
            Self::RemoveSigner(_) => "RemoveSigner",
        }
    }
}

/// What of the window a values message may need.
pub struct Ctx<'a> {
    pub window: &'a adw::ApplicationWindow,
    pub toasts: &'a adw::ToastOverlay,
    pub client: &'a Client,
    pub config: &'a Config,
    pub session: &'a mut Session,
}

impl Ctx<'_> {
    fn toast(&self, text: &str) {
        self.toasts
            .add_toast(adw::Toast::builder().title(text).use_markup(false).build());
    }

    fn tell(&self, heading: &str, body: &str) {
        let dialog = adw::AlertDialog::builder()
            .heading(heading)
            .body(body)
            .close_response("close")
            .build();
        dialog.add_response("close", &gettext("_Close"));
        dialog.present(Some(self.window));
    }
}

type Emit = Rc<dyn Fn(ValuesMsg)>;

/// A sitting under way.
struct Sitting {
    cancel: Arc<AtomicBool>,
    /// The lookups being made now, by their places in the run.
    under_way: Vec<usize>,
    spent: Spent,
}

fn tier_label(tier: Tier) -> String {
    match tier {
        Tier::A => gettext("Slabs, signed books, and books from before 1980"),
        Tier::B => gettext("Keys, variants, and books from the 1980s"),
        Tier::C => gettext("Common books from 1990 on"),
    }
}

fn basis_label(basis: Basis) -> String {
    match basis {
        Basis::Sold => gettext("Sold listings"),
        Basis::SoldUngraded => gettext("Sold listings, grade not stated"),
        Basis::Interpolated => gettext("Sold listings at nearby grades"),
        Basis::Asking => gettext("Asking prices"),
        Basis::Estimate => gettext("Estimate, no sales found"),
    }
}

fn confidence_label(confidence: Confidence) -> String {
    match confidence {
        Confidence::High => gettext("Sure"),
        Confidence::Medium => gettext("Fairly sure"),
        Confidence::Low => gettext("Unsure"),
    }
}

/// A range as shown: `$3–$5`.
fn range_text(low: i64, high: i64) -> String {
    format!("{}\u{2013}{}", values::dollars(low), values::dollars(high))
}

/// The book a lookup is of, in a line.
fn book_title(facts: &Facts) -> String {
    let mut title = facts.series.clone();
    if let Some(year) = facts.start_year {
        title.push_str(&format!(" ({year})"));
    }
    if !facts.number.is_empty() {
        title.push_str(&format!(" #{}", facts.number));
    }
    if !facts.variant.is_empty() {
        title.push_str(&format!(", {}", facts.variant));
    }
    if let Some(printing) = facts.printing.filter(|printing| *printing > 1) {
        title.push_str(&gettext_f(
            ", printing {number}",
            &[("number", &printing.to_string())],
        ));
    }
    title
}

/// A copy's condition, in a few words.
fn condition(facts: &Facts) -> String {
    let grade = facts.grade.map(|grade| grade.to_string());
    match (facts.grade_type, grade, facts.book_condition) {
        (Some(company), Some(grade), _) if company.is_company() => {
            format!("{} {grade}", company.code().to_uppercase())
        }
        (Some(company), None, _) if company.is_company() => company.code().to_uppercase(),
        (_, Some(grade), _) => gettext_f("raw {grade}", &[("grade", &grade)]),
        (_, None, Some(book)) => book.replace('_', " "),
        (_, None, None) => gettext("not graded"),
    }
}

fn plain_row(title: &str, subtitle: &str) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(title)
        .subtitle(subtitle)
        .subtitle_lines(12)
        .subtitle_selectable(true)
        .build();
    row.set_use_markup(false);
    row
}

fn pill(label: &str, classes: &[&str]) -> gtk::Button {
    let mut all = vec!["pill"];
    all.extend_from_slice(classes);
    gtk::Button::builder()
        .label(label)
        .use_underline(true)
        .halign(gtk::Align::Center)
        .css_classes(all)
        .build()
}

fn clear(list: &gtk::ListBox) {
    while let Some(row) = list.first_child() {
        list.remove(&row);
    }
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

fn boxed_list() -> gtk::ListBox {
    gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build()
}

/// Dollars as typed, such as `1,250` or `$4.50`, in cents.
fn typed_cents(text: &str) -> Option<i64> {
    let plain: String = text
        .trim()
        .trim_start_matches('$')
        .chars()
        .filter(|c| *c != ',')
        .collect();
    parse_cents(&plain).ok()
}

/// A premium as an entry shows it: plain dollars, cents only if any.
fn entry_dollars(cents: i64) -> String {
    values::dollars(cents).replace(['$', ','], "")
}

/// The scope filters of the review list.
const FILTERS: usize = 5;

pub struct Values {
    pub root: adw::NavigationView,
    emit: Emit,
    input: relm4::Sender<AppMsg>,
    stack: gtk::Stack,
    // The form that says which copies to value.
    file_note: gtk::Label,
    tier: adw::ComboRow,
    series: adw::EntryRow,
    since: adw::EntryRow,
    scope_count: gtk::Label,
    start: gtk::Button,
    // The run.
    progress: gtk::Label,
    counts: gtk::Label,
    status: gtk::Label,
    now: gtk::ListBox,
    stop: gtk::Button,
    go_on: gtk::Button,
    retry: gtk::Button,
    review: gtk::Button,
    save_values: gtk::Button,
    save_detail: gtk::Button,
    discard: gtk::Button,
    // The review list, a lookup's page, and the signers.
    filter: gtk::DropDown,
    review_total: gtk::Label,
    review_list: gtk::ListBox,
    book: adw::Bin,
    book_page: adw::NavigationPage,
    signer_list: gtk::ListBox,

    collection: Option<Collection>,
    run: Option<Arc<Mutex<ValueRun>>>,
    table: SignerTable,
    sitting: Option<Sitting>,
    /// Why the last sitting ended.
    last: Option<Stopped>,
    /// The signer being researched.
    researching: Option<String>,
    open: Option<usize>,
}

impl Values {
    /// Builds the pages and reads the kept run and signer table.
    /// Anything that could not be read is set aside, and said in the
    /// returned lines.
    pub fn new(
        menu: &gtk::MenuButton,
        books: &gtk::Button,
        input: relm4::Sender<AppMsg>,
    ) -> (Self, Vec<String>) {
        let emit: Emit = {
            let input = input.clone();
            Rc::new(move |msg| input.emit(AppMsg::Values(msg)))
        };
        let button = |label: &str, classes: &[&str], msg: fn() -> ValuesMsg| {
            let button = pill(label, classes);
            let emit = emit.clone();
            button.connect_clicked(move |_| emit(msg()));
            button
        };
        let column = || {
            gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(18)
                .build()
        };
        let label = |classes: &[&str]| {
            gtk::Label::builder()
                .xalign(0.0)
                .wrap(true)
                .css_classes(classes)
                .build()
        };

        // Nothing opened yet.
        let open = button(
            &gettext("_Open an Export…"),
            &["suggested-action"],
            || ValuesMsg::Open,
        );
        let none = adw::StatusPage::builder()
            .icon_name("folder-documents-symbolic")
            .title(gettext("Value a Collection"))
            .description(gettext(
                "Open a full export made in MyLongboxDB. Each copy is looked up for what it \
                 sells for, and you get a values file that MyLongboxDB reads with Update Values \
                 from a File.\n\nOnly what a price turns on is sent to your provider: the \
                 series, number, edition and condition of a copy. Never its Copy ID, what you \
                 paid, who sold it, where it is kept, your tags or your notes, and no photos.",
            ))
            .child(&open)
            .build();

        // Which copies.
        let file_note = label(&[]);
        let tiers: Vec<String> = std::iter::once(gettext("Every copy"))
            .chain(Tier::ALL.into_iter().map(tier_label))
            .collect();
        let tier = adw::ComboRow::builder()
            .title(gettext("Which Copies"))
            .model(&gtk::StringList::new(
                &tiers.iter().map(String::as_str).collect::<Vec<_>>(),
            ))
            .build();
        let series = adw::EntryRow::builder()
            .title(gettext("Only This Series (blank for all)"))
            .build();
        let since = adw::EntryRow::builder()
            .title(gettext(
                "Leave Out Copies Valued On or After (such as 2026-12-01)",
            ))
            .build();
        {
            let emit = emit.clone();
            tier.connect_selected_notify(move |_| emit(ValuesMsg::Scope));
        }
        for row in [&series, &since] {
            let emit = emit.clone();
            row.connect_changed(move |_| emit(ValuesMsg::Scope));
        }
        let scope = adw::PreferencesGroup::new();
        scope.add(&tier);
        scope.add(&series);
        scope.add(&since);
        let scope_count = label(&["heading"]);
        let start = button(&gettext("_Start…"), &["suggested-action"], || {
            ValuesMsg::Start
        });
        let another = button(&gettext("Open _Another Export"), &[], || ValuesMsg::Another);
        let form = column();
        form.append(&file_note);
        form.append(&scope);
        form.append(&scope_count);
        form.append(&start);
        form.append(&another);

        // The run.
        let progress = label(&["title-2"]);
        let counts = label(&[]);
        let status = label(&["heading"]);
        let now = boxed_list();
        let stop = button(&gettext("_Stop"), &[], || ValuesMsg::Stop);
        let go_on = button(&gettext("_Go On…"), &["suggested-action"], || {
            ValuesMsg::Start
        });
        let retry = button(&gettext("_Try Failed Lookups Again"), &[], || {
            ValuesMsg::RetryFailed
        });
        let review = button(&gettext("_Review"), &[], || ValuesMsg::Review);
        let signers = button(&gettext("Si_gners…"), &[], || ValuesMsg::Signers);
        let save_values = button(&gettext("Save _Values File…"), &[], || {
            ValuesMsg::SaveValues
        });
        let save_detail = button(&gettext("Save _Detail File…"), &[], || {
            ValuesMsg::SaveDetail
        });
        let discard = button(
            &gettext("Dis_card This Run…"),
            &["destructive-action"],
            || ValuesMsg::Discard,
        );
        let run_column = column();
        for widget in [
            progress.upcast_ref::<gtk::Widget>(),
            counts.upcast_ref(),
            status.upcast_ref(),
            now.upcast_ref(),
            stop.upcast_ref(),
            go_on.upcast_ref(),
            retry.upcast_ref(),
            review.upcast_ref(),
            signers.upcast_ref(),
            save_values.upcast_ref(),
            save_detail.upcast_ref(),
            discard.upcast_ref(),
        ] {
            run_column.append(widget);
        }

        let other_provider = adw::StatusPage::builder()
            .icon_name("dialog-information-symbolic")
            .title(gettext("Valuing Needs Anthropic"))
            .description(gettext(
                "Sales are read from pages of sold listings with Anthropic's web tools, which \
                 the app cannot use through OpenRouter. Set the app up with an Anthropic key \
                 to value a collection.",
            ))
            .build();
        let stack = gtk::Stack::new();
        stack.add_named(&none, Some("none"));
        stack.add_named(&other_provider, Some("other-provider"));
        stack.add_named(&scrolled(&form), Some("scope"));
        stack.add_named(&scrolled(&run_column), Some("run"));
        let header = adw::HeaderBar::new();
        header.pack_start(books);
        header.pack_end(menu);
        let main = adw::ToolbarView::new();
        main.add_top_bar(&header);
        main.set_content(Some(&stack));

        // The review list.
        let names = [
            gettext("Every lookup"),
            gettext("Waiting for your look"),
            gettext("In the values file"),
            gettext("No price"),
            gettext("Signed copies"),
        ];
        debug_assert_eq!(names.len(), FILTERS);
        let filter =
            gtk::DropDown::from_strings(&names.iter().map(String::as_str).collect::<Vec<_>>());
        {
            let emit = emit.clone();
            filter.connect_selected_notify(move |_| emit(ValuesMsg::Filter));
        }
        let review_total = label(&["heading"]);
        let review_list = boxed_list();
        let review_column = column();
        review_column.append(&filter);
        review_column.append(&review_total);
        review_column.append(&review_list);
        let review_view = adw::ToolbarView::new();
        review_view.add_top_bar(&adw::HeaderBar::new());
        review_view.set_content(Some(&scrolled(&review_column)));

        let book = adw::Bin::new();
        let book_view = adw::ToolbarView::new();
        book_view.add_top_bar(&adw::HeaderBar::new());
        book_view.set_content(Some(&book));
        let book_page = adw::NavigationPage::builder()
            .title(gettext("Value"))
            .tag("book")
            .child(&book_view)
            .build();

        let signer_note = label(&[]);
        signer_note.set_label(&gettext(
            "A signed book is priced as if nobody had signed it, and a premium from this table \
             is added, so that two books one person signed gain alike. A copy signed by someone \
             with no entry here waits for one before it goes into the values file. Research \
             sends your provider the signer's name and nothing else.",
        ));
        let signer_list = boxed_list();
        let signer_column = column();
        signer_column.append(&signer_note);
        signer_column.append(&signer_list);
        let signer_view = adw::ToolbarView::new();
        signer_view.add_top_bar(&adw::HeaderBar::new());
        signer_view.set_content(Some(&scrolled(&signer_column)));

        let root = adw::NavigationView::new();
        root.add(
            &adw::NavigationPage::builder()
                .title(gettext("Value a Collection"))
                .tag("main")
                .child(&main)
                .build(),
        );
        root.add(
            &adw::NavigationPage::builder()
                .title(gettext("Review Values"))
                .tag("review")
                .child(&review_view)
                .build(),
        );
        root.add(&book_page);
        root.add(
            &adw::NavigationPage::builder()
                .title(gettext("Signers"))
                .tag("signers")
                .child(&signer_view)
                .build(),
        );

        // What cannot be read is set aside, not lost and not overwritten.
        let mut problems = Vec::new();
        let run = match ValueRun::load(&run_path()) {
            Ok(run) => run,
            Err(why) => {
                let _ = std::fs::rename(run_path(), run_path().with_extension("unreadable.json"));
                problems.push(gettext_f(
                    "The kept run of values could not be read and was set aside: {why}",
                    &[("why", &why)],
                ));
                None
            }
        };
        let table = match SignerTable::load(&signers_path()) {
            Ok(table) => table,
            Err(why) => {
                let _ = std::fs::rename(
                    signers_path(),
                    signers_path().with_extension("unreadable.json"),
                );
                problems.push(gettext_f(
                    "The signer table could not be read and was set aside: {why}",
                    &[("why", &why)],
                ));
                SignerTable::default()
            }
        };
        let values = Self {
            root,
            emit,
            input,
            stack,
            file_note,
            tier,
            series,
            since,
            scope_count,
            start,
            progress,
            counts,
            status,
            now,
            stop,
            go_on,
            retry,
            review,
            save_values,
            save_detail,
            discard,
            filter,
            review_total,
            review_list,
            book,
            book_page,
            signer_list,
            collection: None,
            run: run.map(|run| Arc::new(Mutex::new(run))),
            table,
            sitting: None,
            last: None,
            researching: None,
            open: None,
        };
        (values, problems)
    }

    /// Whether lookups are being made, which closing the window would
    /// cut short.
    pub fn busy(&self) -> bool {
        self.sitting.is_some() || self.researching.is_some()
    }

    /// Stops asking for more lookups, as when the window closes.
    pub fn cancel(&self) {
        if let Some(sitting) = &self.sitting {
            sitting.cancel.store(true, Ordering::Relaxed);
        }
    }

    fn with_run<R>(&self, read: impl FnOnce(&ValueRun) -> R) -> Option<R> {
        let run = self.run.as_ref()?;
        let run = run.lock().unwrap_or_else(|e| e.into_inner());
        Some(read(&run))
    }

    /// Changes the run and writes it, under the one lock a sitting also
    /// writes under, so two writes never cross.
    fn change<R>(&self, ctx: &Ctx<'_>, change: impl FnOnce(&mut ValueRun) -> R) -> Option<R> {
        let run = self.run.as_ref()?;
        let mut run = run.lock().unwrap_or_else(|e| e.into_inner());
        let result = change(&mut run);
        if let Err(e) = run.save(&run_path()) {
            ctx.toast(&gettext_f(
                "The run could not be saved: {why}",
                &[("why", &e.to_string())],
            ));
        }
        Some(result)
    }

    fn scope(&self) -> Result<Scope, ()> {
        let since = self.since.text();
        let not_valued_since = match since.trim() {
            "" => None,
            text => Some(text.parse::<Date>().map_err(|_| ())?),
        };
        let series = self.series.text().trim().to_owned();
        Ok(Scope {
            not_valued_since,
            tier: match self.tier.selected() {
                0 => None,
                n => Tier::ALL.get(n as usize - 1).copied(),
            },
            series: (!series.is_empty()).then_some(series),
        })
    }

    /// Shows the page as things stand.
    pub fn show(&self, config: &Config) {
        if config.provider != Some(ProviderChoice::Anthropic) {
            self.stack.set_visible_child_name("other-provider");
            return;
        }
        if self.run.is_some() {
            self.show_run(config);
            self.stack.set_visible_child_name("run");
        } else if let Some(collection) = &self.collection {
            self.show_scope(collection);
            self.stack.set_visible_child_name("scope");
        } else {
            self.stack.set_visible_child_name("none");
        }
    }

    fn show_scope(&self, collection: &Collection) {
        let left_out = collection
            .notes
            .iter()
            .filter(|note| note.problem.left_out())
            .count();
        let mut note = gettext_f(
            "The export holds {count} copies.",
            &[("count", &collection.copies.len().to_string())],
        );
        if left_out > 0 {
            note.push(' ');
            note.push_str(&gettext_f(
                "{count} rows could not be used and are left out.",
                &[("count", &left_out.to_string())],
            ));
        }
        self.file_note.set_label(&note);
        match self.scope() {
            Ok(scope) => {
                self.since.remove_css_class("error");
                let run = ValueRun::new(&collection.copies, &scope, today());
                let copies: usize = run.groups.iter().map(|group| group.copies.len()).sum();
                self.scope_count.set_label(&gettext_f(
                    "{copies} copies to value, in {lookups} lookups: copies of one edition in \
                     one condition share a lookup.",
                    &[
                        ("copies", &copies.to_string()),
                        ("lookups", &run.groups.len().to_string()),
                    ],
                ));
                self.start.set_sensitive(!run.groups.is_empty());
            }
            Err(()) => {
                self.since.add_css_class("error");
                self.scope_count
                    .set_label(&gettext("The date is not one, such as 2026-12-01."));
                self.start.set_sensitive(false);
            }
        }
    }

    fn show_run(&self, config: &Config) {
        let Some((counts, total, copies, cost, cost_known, estimate)) = self.with_run(|run| {
            (
                run.counts(),
                run.groups.len(),
                run.groups
                    .iter()
                    .map(|group| group.copies.len())
                    .sum::<usize>(),
                run.cost,
                run.cost_known,
                anthropic_price(&config.model).map(|price| run.estimate(&price, today())),
            )
        }) else {
            return;
        };
        let done = total - counts.pending;
        self.progress.set_label(&gettext_f(
            "{done} of {total} lookups done",
            &[("done", &done.to_string()), ("total", &total.to_string())],
        ));
        let mut cost = cost_dollars(cost);
        if !cost_known {
            cost = gettext_f("{cost}, and some of it unknown", &[("cost", &cost)]);
        }
        let mut line = gettext_f(
            "{copies} copies. {priced} lookups priced, {none} found no price, {failed} failed. \
             Spent {cost} in all.",
            &[
                ("copies", &copies.to_string()),
                ("priced", &counts.priced.to_string()),
                ("none", &counts.not_priced.to_string()),
                ("failed", &counts.failed.to_string()),
                ("cost", &cost),
            ],
        );
        if let Some(estimate) = estimate.filter(|_| counts.pending > 0) {
            line.push(' ');
            line.push_str(&gettext_f(
                "What is left should cost about {likely}, and at most {most}.",
                &[
                    ("likely", &cost_dollars(estimate.likely)),
                    ("most", &cost_dollars(estimate.most)),
                ],
            ));
        }
        self.counts.set_label(&line);
        let stopping = self
            .sitting
            .as_ref()
            .is_some_and(|sitting| sitting.cancel.load(Ordering::Relaxed));
        let status = match (&self.sitting, &self.last) {
            // A request already sent cannot be called back, and is paid
            // for; with web search it can take some minutes.
            (Some(_), _) if stopping => gettext(
                "Stopping: lookups already under way finish first, and are paid for. Nothing \
                 done is lost.",
            ),
            (Some(sitting), _) => gettext_f(
                "Looking up. This sitting has spent {cost}.",
                &[("cost", &cost_dollars(sitting.spent.cost))],
            ),
            (None, _) if counts.pending == 0 => gettext("Every lookup is done."),
            (None, Some(Stopped::CostLimit)) => {
                gettext("Stopped at this sitting's cost limit. Go on when you like.")
            }
            (None, Some(Stopped::Refused(why))) => gettext_f(
                "Stopped: the provider refused the key or the account. {why}",
                &[("why", why)],
            ),
            (None, Some(Stopped::Failing(why))) => gettext_f(
                "Stopped after five lookups in a row failed. The last: {why}",
                &[("why", why)],
            ),
            (None, Some(Stopped::NotSaved(why))) => gettext_f(
                "Stopped, as the run could not be saved: {why}",
                &[("why", why)],
            ),
            (None, _) => gettext("Stopped. Go on when you like: nothing done is lost."),
        };
        self.status.set_label(&status);
        clear(&self.now);
        let under_way = self
            .sitting
            .as_ref()
            .map(|sitting| sitting.under_way.clone())
            .unwrap_or_default();
        self.with_run(|run| {
            for index in &under_way {
                if let Some(group) = run.groups.get(*index) {
                    let row = plain_row(&book_title(&group.facts), &condition(&group.facts));
                    row.add_suffix(&adw::Spinner::new());
                    self.now.append(&row);
                }
            }
        });
        self.now.set_visible(!under_way.is_empty());
        let idle = self.sitting.is_none();
        self.stop.set_visible(!idle);
        self.stop.set_sensitive(!stopping);
        self.go_on.set_visible(idle && counts.pending > 0);
        self.retry.set_visible(idle && counts.failed > 0);
        let any = done > 0;
        self.review.set_visible(any);
        self.save_values.set_visible(any);
        self.save_detail.set_visible(any);
        self.discard.set_visible(idle);
    }

    fn passes(&self, filter: u32, group: &RunGroup, values: &[&CopyValue<'_>]) -> bool {
        match filter {
            1 => {
                group.settled().is_some() && values.iter().any(|value| !value.included)
                    || matches!(&group.state, State::Priced(value) if !value.question.is_empty())
            }
            2 => values.iter().any(|value| value.included),
            3 => matches!(group.state, State::NotPriced { .. } | State::Failed(_)),
            4 => group.copies.iter().any(|copy| !copy.signatures.is_empty()),
            _ => true,
        }
    }

    fn show_review(&self) {
        clear(&self.review_list);
        let filter = self.filter.selected();
        self.with_run(|run| {
            let values = copy_values(run, &self.table);
            let included: Vec<&CopyValue<'_>> =
                values.iter().filter(|value| value.included).collect();
            let total: i64 = included.iter().map(|value| value.high_cents).sum();
            let low: i64 = included.iter().map(|value| value.low_cents).sum();
            self.review_total.set_label(&gettext_f(
                "The values file would hold {count} values: {low} to {high} in all, the high \
                 end being what is stated.",
                &[
                    ("count", &included.len().to_string()),
                    ("low", &values::dollars(low)),
                    ("high", &values::dollars(total)),
                ],
            ));
            for (index, group) in run.groups.iter().enumerate() {
                let of_group: Vec<&CopyValue<'_>> =
                    values.iter().filter(|value| value.group == index).collect();
                if matches!(group.state, State::Pending) && group.settled().is_none()
                    || !self.passes(filter, group, &of_group)
                {
                    continue;
                }
                self.review_list
                    .append(&self.review_row(index, group, &of_group));
            }
        });
    }

    fn review_row(
        &self,
        index: usize,
        group: &RunGroup,
        values: &[&CopyValue<'_>],
    ) -> adw::ActionRow {
        let mut title = format!("{}, {}", book_title(&group.facts), condition(&group.facts));
        if group.copies.len() > 1 {
            title.push_str(&gettext_f(
                " \u{2014} {count} copies",
                &[("count", &group.copies.len().to_string())],
            ));
        }
        let mut wants_look = false;
        let subtitle = match (group.settled(), &group.state) {
            (Some(settled), state) => {
                let mut text = format!(
                    "{} \u{00b7} {} \u{00b7} {}",
                    range_text(settled.low_cents, settled.high_cents),
                    if settled.own {
                        gettext("your range")
                    } else {
                        basis_label(settled.basis)
                    },
                    confidence_label(settled.confidence),
                );
                let premium = values.iter().map(|value| value.premium.high).max();
                if let Some(premium) = premium.filter(|premium| *premium > 0) {
                    text.push_str(&gettext_f(
                        " \u{00b7} signatures add up to {premium}",
                        &[("premium", &values::dollars(premium))],
                    ));
                }
                if values
                    .iter()
                    .any(|value| value.waits_for().next().is_some())
                {
                    wants_look = true;
                    text.push_str(&gettext(" \u{00b7} waits for a signer's premium"));
                }
                if let State::Priced(value) = state
                    && !value.question.is_empty()
                {
                    wants_look = true;
                    text.push_str(&gettext(" \u{00b7} has a question for you"));
                }
                text
            }
            (None, State::NotPriced { why, .. }) => {
                gettext_f("No price found: {why}", &[("why", why)])
            }
            (None, State::Failed(why)) => gettext_f("The lookup failed: {why}", &[("why", why)]),
            (None, _) => gettext("Not yet looked up"),
        };
        let row = adw::ActionRow::builder()
            .title(title)
            .subtitle(subtitle)
            .title_lines(2)
            .subtitle_lines(3)
            .activatable(true)
            .build();
        row.set_use_markup(false);
        if group.settled().is_some() {
            let tick = gtk::CheckButton::builder()
                .active(group.included())
                .valign(gtk::Align::Center)
                .tooltip_text(gettext("Put this value in the values file"))
                .build();
            let emit = self.emit.clone();
            tick.connect_toggled(move |tick| emit(ValuesMsg::Tick(index, tick.is_active())));
            row.add_prefix(&tick);
        }
        if wants_look {
            row.add_suffix(
                &gtk::Image::builder()
                    .icon_name("dialog-warning-symbolic")
                    .css_classes(["warning"])
                    .tooltip_text(gettext("Wants your look"))
                    .build(),
            );
        }
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        let emit = self.emit.clone();
        row.connect_activated(move |_| emit(ValuesMsg::OpenGroup(index)));
        row
    }

    /// Builds the page of one lookup: its range, what it rests on, what
    /// it asks, and its copies.
    fn show_book(&self, index: usize) {
        let page = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(18)
            .build();
        let emit = &self.emit;
        let action = |label: &str, msg: ValuesMsg| {
            let button = gtk::Button::builder()
                .label(label)
                .use_underline(true)
                .valign(gtk::Align::Center)
                .build();
            let emit = emit.clone();
            let msg = std::cell::RefCell::new(Some(msg));
            button.connect_clicked(move |_| {
                if let Some(msg) = msg.borrow_mut().take() {
                    emit(msg);
                }
            });
            button
        };
        let shown = self.with_run(|run| {
            let Some(group) = run.groups.get(index) else {
                return false;
            };
            self.book_page.set_title(&book_title(&group.facts));
            let values = copy_values(run, &self.table);
            let values: Vec<&CopyValue<'_>> =
                values.iter().filter(|value| value.group == index).collect();
            let found = match &group.state {
                State::Priced(value) => Some(value.as_ref()),
                _ => None,
            };

            let value = adw::PreferencesGroup::builder()
                .title(format!(
                    "{}, {}",
                    book_title(&group.facts),
                    condition(&group.facts)
                ))
                .build();
            match group.settled() {
                Some(settled) => {
                    let row = plain_row(
                        &range_text(settled.low_cents, settled.high_cents),
                        &if settled.own {
                            gettext("Your own range, as if nobody had signed the book")
                        } else {
                            gettext_f(
                                "{basis}, as if nobody had signed the book",
                                &[("basis", &basis_label(settled.basis))],
                            )
                        },
                    );
                    row.add_suffix(
                        &gtk::Label::builder()
                            .label(confidence_label(settled.confidence))
                            .valign(gtk::Align::Center)
                            .css_classes(["caption-heading"])
                            .build(),
                    );
                    value.add(&row);
                    let tick = adw::SwitchRow::builder()
                        .title(gettext("Put in the Values File"))
                        .subtitle(gettext(
                            "The high end is the value stated; the range goes in its source.",
                        ))
                        .active(group.included())
                        .build();
                    let emit = emit.clone();
                    tick.connect_active_notify(move |tick| {
                        emit(ValuesMsg::Tick(index, tick.is_active()));
                    });
                    value.add(&tick);
                }
                None => {
                    let why = match &group.state {
                        State::NotPriced { why, .. } => {
                            gettext_f("No price found: {why}", &[("why", why)])
                        }
                        State::Failed(why) => {
                            gettext_f("The lookup failed: {why}", &[("why", why)])
                        }
                        _ => gettext("Not yet looked up"),
                    };
                    value.add(&plain_row(&gettext("No Range"), &why));
                }
            }
            let own = plain_row(
                &gettext("Your Own Range"),
                &gettext("Set the range yourself, in place of the lookup's."),
            );
            own.add_suffix(&action(&gettext("_Set…"), ValuesMsg::AskRange(index)));
            value.add(&own);
            if !matches!(group.state, State::Pending) {
                let again = plain_row(
                    &gettext("Look Up Again"),
                    &gettext("It is looked up when the run next goes on, and paid for again."),
                );
                again.add_suffix(&action(&gettext("_Again"), ValuesMsg::Again(index)));
                value.add(&again);
            }
            page.append(&value);

            let question = found.map(|value| value.question.as_str()).unwrap_or("");
            if !question.is_empty() {
                let check = adw::PreferencesGroup::builder()
                    .title(gettext("To Check"))
                    .build();
                let row = plain_row(question, "");
                row.add_suffix(&action(&gettext("_Answer…"), ValuesMsg::AskAnswer(index)));
                check.add(&row);
                page.append(&check);
            }

            let difference = found.map(|value| value.difference.as_str()).unwrap_or("");
            if !difference.is_empty() || group.review.answered.is_some() {
                let fix = adw::PreferencesGroup::builder()
                    .title(gettext("To Fix in MyLongboxDB"))
                    .description(gettext(
                        "These are corrections to your records, not values. MyLongboxDB takes \
                         no corrections from a file, so they are yours to make by hand.",
                    ))
                    .build();
                if !difference.is_empty() {
                    fix.add(&plain_row(&gettext("The Pages Show"), difference));
                }
                if let Some((asked, answer)) = &group.review.answered {
                    fix.add(&plain_row(
                        &gettext("You Answered"),
                        &format!("{asked}\n{answer}"),
                    ));
                }
                page.append(&fix);
            }

            if let Some(found) = found {
                let rests = adw::PreferencesGroup::builder()
                    .title(gettext("What the Lookup Found"))
                    .build();
                let add = |title: String, text: &str| {
                    if !text.is_empty() {
                        rests.add(&plain_row(&title, text));
                    }
                };
                add(
                    gettext("Range"),
                    &format!(
                        "{} \u{00b7} {}",
                        range_text(found.low_cents, found.high_cents),
                        basis_label(found.basis)
                    ),
                );
                add(gettext("Edition Priced"), &found.edition);
                add(
                    gettext("Newest Sale"),
                    &found
                        .newest_sale
                        .map(|sale| sale.to_string())
                        .unwrap_or_default(),
                );
                add(gettext("Note"), &found.note);
                add(gettext("What the Checks Found"), &found.flags.join("\n"));
                add(gettext("Sales of Signed Copies"), &found.signed_sales);
                page.append(&rests);

                let sources = adw::PreferencesGroup::builder()
                    .title(gettext("Pages It Rests On"))
                    .build();
                for source in found.used.iter().filter_map(|at| found.sources.get(*at)) {
                    sources.add(&plain_row(
                        &source.title,
                        &format!("{}\n{}", source.url, source.cited_text),
                    ));
                }
                if !found.used.is_empty() {
                    page.append(&sources);
                }
                if !found.research.is_empty() {
                    let report = adw::PreferencesGroup::new();
                    let expander = adw::ExpanderRow::builder()
                        .title(gettext("The Research's Report"))
                        .build();
                    expander.add_row(
                        &gtk::Label::builder()
                            .label(&found.research)
                            .wrap(true)
                            .xalign(0.0)
                            .selectable(true)
                            .margin_top(12)
                            .margin_bottom(12)
                            .margin_start(12)
                            .margin_end(12)
                            .build(),
                    );
                    report.add(&expander);
                    page.append(&report);
                }
            }

            let copies = adw::PreferencesGroup::builder()
                .title(gettext("Copies"))
                .build();
            for copy in &group.copies {
                let value = values
                    .iter()
                    .find(|value| value.copy.copy_id == copy.copy_id);
                let title = gettext_f(
                    "Line {line} of collection.csv",
                    &[("line", &copy.line.to_string())],
                );
                let mut lines = Vec::new();
                if let Some(value) = value {
                    lines.push(range_text(value.low_cents, value.high_cents));
                    for part in &value.premium.parts {
                        let name = part.name.as_str();
                        lines.push(match part.kind {
                            PremiumKind::NoEntry => gettext_f(
                                "{name}: no premium known yet; see Signers",
                                &[("name", name)],
                            ),
                            PremiumKind::Unverified => gettext_f(
                                "{name}: nothing verifies the signature, so it adds nothing",
                                &[("name", name)],
                            ),
                            _ => gettext_f(
                                "{name}: adds {range}",
                                &[("name", name), ("range", &range_text(part.low, part.high))],
                            ),
                        });
                    }
                } else {
                    lines.extend(copy.signatures.iter().map(|s| s.name.clone()));
                }
                if copy.signatures.is_empty() {
                    copies.add(&plain_row(&title, &lines.join("\n")));
                    continue;
                }
                let row = adw::SwitchRow::builder()
                    .title(title)
                    .subtitle(format!(
                        "{}\n{}",
                        lines.join("\n"),
                        gettext(
                            "Turn on if this edition only exists signed: it is then priced as \
                             sold, with no premium added."
                        )
                    ))
                    .active(copy.signed_as_sold)
                    .build();
                row.set_use_markup(false);
                let emit = emit.clone();
                let id = copy.copy_id.to_string();
                row.connect_active_notify(move |row| {
                    emit(ValuesMsg::SignedAsSold(id.clone(), row.is_active()));
                });
                copies.add(&row);
            }
            page.append(&copies);
            true
        });
        if shown == Some(true) {
            self.book.set_child(Some(&scrolled(&page)));
        }
    }

    fn show_signers(&self) {
        clear(&self.signer_list);
        let signed = self.with_run(signers_of).unwrap_or_default();
        let mut names: Vec<(String, usize)> = signed;
        for signer in self.table.signers() {
            if !names
                .iter()
                .any(|(name, _)| self.table.get(name).is_some_and(|s| s.name == signer.name))
            {
                names.push((signer.name.clone(), 0));
            }
        }
        for (name, count) in names {
            let mut lines = Vec::new();
            match self.table.get(&name) {
                Some(signer) => {
                    lines.push(gettext_f(
                        "On a slab {slab}, or {percent}% of a slab worth over $1,000; with a \
                         certificate {certificate}",
                        &[
                            ("slab", &range_text(signer.slab_low, signer.slab_high)),
                            ("percent", &signer.slab_percent.to_string()),
                            (
                                "certificate",
                                &range_text(signer.certificate_low, signer.certificate_high),
                            ),
                        ],
                    ));
                    if !signer.researched.is_empty() {
                        lines.push(gettext_f(
                            "Researched {date}",
                            &[("date", &signer.researched)],
                        ));
                    }
                    if !signer.rests_on.is_empty() {
                        lines.push(signer.rests_on.clone());
                    }
                }
                None => lines.push(gettext("No premium yet")),
            }
            match count {
                0 => {}
                1 => lines.push(gettext("Signed 1 copy of this run")),
                _ => lines.push(gettext_f(
                    "Signed {count} copies of this run",
                    &[("count", &count.to_string())],
                )),
            }
            let row = plain_row(&name, &lines.join("\n"));
            if self.researching.as_deref() == Some(name.as_str()) {
                row.add_suffix(&adw::Spinner::new());
            }
            let button = |label: String, msg: fn(String) -> ValuesMsg| {
                let button = gtk::Button::builder()
                    .label(label)
                    .use_underline(true)
                    .valign(gtk::Align::Center)
                    .sensitive(self.researching.is_none())
                    .build();
                let (emit, name) = (self.emit.clone(), name.clone());
                button.connect_clicked(move |_| emit(msg(name.clone())));
                button
            };
            row.add_suffix(&button(gettext("_Research…"), ValuesMsg::AskSigner));
            row.add_suffix(&button(gettext("_Edit…"), ValuesMsg::EditSigner));
            self.signer_list.append(&row);
        }
    }

    /// Shows again whatever the owner is looking at.
    fn refresh(&self, config: &Config) {
        self.show(config);
        match self.root.visible_page().and_then(|page| page.tag()) {
            Some(tag) if tag == "review" => self.show_review(),
            Some(tag) if tag == "book" => {
                if let Some(index) = self.open {
                    self.show_book(index);
                }
            }
            Some(tag) if tag == "signers" => self.show_signers(),
            _ => {}
        }
    }

    fn ask_range(&self, ctx: &Ctx<'_>, index: usize) {
        let Some(Some((low, high, own))) = self.with_run(|run| {
            let group = run.groups.get(index)?;
            let settled = group.settled();
            Some((
                settled.map(|s| s.low_cents),
                settled.map(|s| s.high_cents),
                group.review.range.is_some(),
            ))
        }) else {
            return;
        };
        let entry = |title: String, cents: Option<i64>| {
            adw::EntryRow::builder()
                .title(title)
                .text(cents.map(entry_dollars).unwrap_or_default())
                .activates_default(true)
                .build()
        };
        let low = entry(gettext("Low End, in Dollars"), low);
        let high = entry(gettext("High End, in Dollars"), high);
        let list = boxed_list();
        list.append(&low);
        list.append(&high);
        let dialog = adw::AlertDialog::builder()
            .heading(gettext("Your Own Range"))
            .body(gettext(
                "What the copy sells for as if nobody had signed it. The high end is the value \
                 stated.",
            ))
            .extra_child(&list)
            .close_response("cancel")
            .default_response("set")
            .build();
        dialog.add_response("cancel", &gettext("_Cancel"));
        if own {
            dialog.add_response("clear", &gettext("Use the _Lookup's"));
        }
        dialog.add_response("set", &gettext("_Set"));
        dialog.set_response_appearance("set", adw::ResponseAppearance::Suggested);
        let read = {
            let (low, high) = (low.clone(), high.clone());
            move || {
                let (low, high) = (typed_cents(&low.text())?, typed_cents(&high.text())?);
                (low <= high).then_some((low, high))
            }
        };
        dialog.set_response_enabled("set", read().is_some());
        for row in [&low, &high] {
            let (read, weak) = (read.clone(), dialog.downgrade());
            row.connect_changed(move |_| {
                if let Some(dialog) = weak.upgrade() {
                    dialog.set_response_enabled("set", read().is_some());
                }
            });
        }
        let emit = self.emit.clone();
        dialog.choose(
            Some(ctx.window),
            None::<&gio::Cancellable>,
            move |response| match response.as_str() {
                "set" => {
                    if let Some(range) = read() {
                        emit(ValuesMsg::Range(index, Some(range)));
                    }
                }
                "clear" => emit(ValuesMsg::Range(index, None)),
                _ => {}
            },
        );
    }

    fn ask_answer(&self, ctx: &Ctx<'_>, index: usize) {
        let question = self
            .with_run(
                |run| match run.groups.get(index).map(|group| &group.state) {
                    Some(State::Priced(value)) => value.question.clone(),
                    _ => String::new(),
                },
            )
            .unwrap_or_default();
        if question.is_empty() {
            return;
        }
        let entry = adw::EntryRow::builder()
            .title(gettext("Your Answer"))
            .max_length(i32::try_from(MAX_ANSWER).unwrap_or(300))
            .activates_default(true)
            .build();
        let list = boxed_list();
        list.append(&entry);
        let dialog = adw::AlertDialog::builder()
            .heading(gettext("Answer the Question"))
            .body(gettext_f(
                "{question}\n\nYour answer is sent to your provider with the book's details \
                 when the book is looked up again, which happens when the run next goes on and \
                 is paid for like any lookup. Write only what the question asks.",
                &[("question", &question)],
            ))
            .extra_child(&list)
            .focus_widget(&entry)
            .close_response("cancel")
            .default_response("answer")
            .build();
        dialog.add_responses(&[
            ("cancel", &gettext("_Cancel")),
            ("answer", &gettext("_Answer")),
        ]);
        dialog.set_response_appearance("answer", adw::ResponseAppearance::Suggested);
        dialog.set_response_enabled("answer", false);
        let weak = dialog.downgrade();
        entry.connect_changed(move |entry| {
            if let Some(dialog) = weak.upgrade() {
                dialog.set_response_enabled("answer", !entry.text().trim().is_empty());
            }
        });
        let emit = self.emit.clone();
        dialog.choose(
            Some(ctx.window),
            None::<&gio::Cancellable>,
            move |response| {
                if response == "answer" {
                    emit(ValuesMsg::Answer(index, entry.text().to_string()));
                }
            },
        );
    }

    fn edit_signer(&self, ctx: &Ctx<'_>, name: &str, found: Option<&Signer>) {
        let known = found.or_else(|| self.table.get(name)).cloned();
        let money = |title: String, cents: Option<i64>| {
            adw::EntryRow::builder()
                .title(title)
                .text(cents.map(entry_dollars).unwrap_or_else(|| "0".into()))
                .build()
        };
        let known = known.as_ref();
        let slab_low = money(
            gettext("On a Slab, Low End in Dollars"),
            known.map(|s| s.slab_low),
        );
        let slab_high = money(
            gettext("On a Slab, High End in Dollars"),
            known.map(|s| s.slab_high),
        );
        let percent = adw::EntryRow::builder()
            .title(gettext("Percent of a Slab Worth Over $1,000"))
            .text(known.map_or_else(|| "0".into(), |s| s.slab_percent.to_string()))
            .build();
        let certificate_low = money(
            gettext("With a Certificate, Low End in Dollars"),
            known.map(|s| s.certificate_low),
        );
        let certificate_high = money(
            gettext("With a Certificate, High End in Dollars"),
            known.map(|s| s.certificate_high),
        );
        let rests_on = adw::EntryRow::builder()
            .title(gettext("What It Rests On"))
            .text(known.map(|s| s.rests_on.clone()).unwrap_or_default())
            .build();
        let list = boxed_list();
        for row in [
            &slab_low,
            &slab_high,
            &percent,
            &certificate_low,
            &certificate_high,
            &rests_on,
        ] {
            list.append(row);
        }
        let in_table = self.table.get(name).is_some();
        let dialog = adw::AlertDialog::builder()
            .heading(name)
            .body(if found.is_some() {
                gettext(
                    "What the research found. Read what it rests on before using it: news it \
                     reports, such as a death, is not verified.",
                )
            } else {
                gettext("What this signer's signature adds to a book's price.")
            })
            .extra_child(&list)
            .close_response("cancel")
            .default_response("save")
            .build();
        dialog.add_response("cancel", &gettext("_Cancel"));
        if in_table && found.is_none() {
            dialog.add_response("remove", &gettext("_Remove"));
            dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
        }
        dialog.add_response("save", &gettext("_Use These"));
        dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
        let researched = known.map(|s| s.researched.clone()).unwrap_or_default();
        let name = name.to_owned();
        let read = move || {
            Some(Signer {
                name: name.clone(),
                slab_low: typed_cents(&slab_low.text())?,
                slab_high: typed_cents(&slab_high.text())?,
                slab_percent: percent.text().trim().parse().ok()?,
                certificate_low: typed_cents(&certificate_low.text())?,
                certificate_high: typed_cents(&certificate_high.text())?,
                rests_on: rests_on.text().to_string(),
                researched: researched.clone(),
            })
        };
        let emit = self.emit.clone();
        let toasts = ctx.toasts.clone();
        dialog.choose(
            Some(ctx.window),
            None::<&gio::Cancellable>,
            move |response| match (response.as_str(), read()) {
                ("save", Some(signer)) => emit(ValuesMsg::SignerSet(Box::new(signer))),
                ("save", None) => toasts.add_toast(adw::Toast::new(&gettext(
                    "Nothing was changed: an amount could not be read.",
                ))),
                ("remove", Some(signer)) => emit(ValuesMsg::RemoveSigner(signer.name)),
                _ => {}
            },
        );
    }

    /// Asks before spending: what it should cost, and the passphrase
    /// when the key is saved.
    fn ask(&self, ctx: &Ctx<'_>, job: Job) {
        let price = anthropic_price(&ctx.config.model);
        let cost = |estimate: Option<Estimate>| match estimate {
            Some(e) => gettext_f(
                "With {model}, this should cost about {likely}, and at most {most}, web \
                 searches included.",
                &[
                    ("model", &ctx.config.model),
                    ("likely", &cost_dollars(e.likely)),
                    ("most", &cost_dollars(e.most)),
                ],
            ),
            None => gettext_f(
                "The cost with {model} is not known in advance.",
                &[("model", &ctx.config.model)],
            ),
        };
        let emit = self.emit.clone();
        match job {
            Job::Sitting(_) => {
                let Some((pending, estimate)) = self.with_run(|run| {
                    (
                        run.counts().pending,
                        price.map(|price| run.estimate(&price, today())),
                    )
                }) else {
                    return;
                };
                let body = gettext_f(
                    "{cost} It can take hours. You can stop at any time and go on later; every \
                     finished lookup is kept as it is made.",
                    &[("cost", &cost(estimate))],
                );
                // The limit is offered only when the model's prices are
                // known, as it is kept by setting aside what each lookup
                // can cost at most.
                let limit = estimate.map(|estimate| {
                    const PER_DOLLAR: i64 = 1_000_000_000_000;
                    let most = ((estimate.most.0 - 1) / PER_DOLLAR + 1).clamp(1, 100_000);
                    let row = adw::SpinRow::with_range(1.0, 100_000.0, 1.0);
                    row.set_title(&gettext("Stop This Sitting Before It Has Cost, in Dollars"));
                    row.set_value(most as f64);
                    row
                });
                let heading = if pending == 1 {
                    gettext("Look Up 1 Value?")
                } else {
                    gettext_f(
                        "Look Up {count} Values?",
                        &[("count", &pending.to_string())],
                    )
                };
                let extra = limit.clone();
                confirm_spend(
                    ctx.window,
                    &heading,
                    &body,
                    &gettext("_Look Up"),
                    ctx.session.is_saved(),
                    extra.as_ref().map(|row| row.upcast_ref::<gtk::Widget>()),
                    move |passphrase| {
                        let limit = limit.as_ref().map(|row| row.value() as i64);
                        emit(ValuesMsg::Confirmed(Job::Sitting(limit), passphrase));
                    },
                );
            }
            Job::Signer(name) => {
                let estimate =
                    price.map(|price| estimate_signer(&price, &SignerSettings::thorough(today())));
                let body = gettext_f(
                    "Your provider is sent the name {name} and nothing else of your \
                     collection, and searches for what the signature adds to a book's price. \
                     You see what it found before the table changes. {cost}",
                    &[("name", &name), ("cost", &cost(estimate))],
                );
                confirm_spend(
                    ctx.window,
                    &gettext("Research This Signer?"),
                    &body,
                    &gettext("_Research"),
                    ctx.session.is_saved(),
                    None,
                    move |passphrase| {
                        emit(ValuesMsg::Confirmed(Job::Signer(name.clone()), passphrase));
                    },
                );
            }
        }
    }

    /// Starts what the owner confirmed, on a thread of its own.
    fn begin(&mut self, ctx: &Ctx<'_>, job: Job, key: Option<ApiKey>) {
        let Some(key) = key else {
            ctx.toast(&gettext(
                "There is no key for this provider; set the app up again.",
            ));
            return;
        };
        let (client, model, input) = (
            ctx.client.clone(),
            ctx.config.model.clone(),
            self.input.clone(),
        );
        match job {
            Job::Sitting(limit) => {
                if self.sitting.is_some() {
                    return;
                }
                let Some(run) = self.run.clone() else {
                    return;
                };
                let cancel = Arc::new(AtomicBool::new(false));
                self.sitting = Some(Sitting {
                    cancel: cancel.clone(),
                    under_way: Vec::new(),
                    spent: Spent::default(),
                });
                self.last = None;
                let options = ValueOptions {
                    cost_limit: limit
                        .map(|dollars| Picodollars(dollars.saturating_mul(1_000_000_000_000)))
                        .zip(anthropic_price(&model)),
                    ..ValueOptions::new(today())
                };
                let path = run_path();
                gio::spawn_blocking(move || {
                    let provider = AnthropicLookup {
                        api: Anthropic::new(&client, &key),
                        model,
                    };
                    let summary = run_values(
                        &provider,
                        &run,
                        &options,
                        &cancel,
                        &|run| run.save(&path),
                        &|event| input.emit(AppMsg::Values(ValuesMsg::Event(event))),
                    );
                    input.emit(AppMsg::Values(ValuesMsg::Done(summary)));
                });
            }
            Job::Signer(name) => {
                if self.researching.is_some() {
                    return;
                }
                self.researching = Some(name.clone());
                gio::spawn_blocking(move || {
                    let provider = AnthropicLookup {
                        api: Anthropic::new(&client, &key),
                        model,
                    };
                    let mut spent = Spent::default();
                    let found = research_signer(
                        &provider,
                        &name,
                        &SignerSettings::thorough(today()),
                        &AtomicBool::new(false),
                        &mut spent,
                    )
                    .map_err(|e| e.to_string());
                    input.emit(AppMsg::Values(ValuesMsg::SignerFound(name, found, spent)));
                });
            }
        }
    }

    fn save_table(&self, ctx: &Ctx<'_>) {
        if let Err(e) = self.table.save(&signers_path()) {
            ctx.toast(&gettext_f(
                "The signer table could not be saved: {why}",
                &[("why", &e.to_string())],
            ));
        }
    }

    /// Asks where to save a file of the run, then writes it.
    fn save_file(&self, ctx: &Ctx<'_>, detail: bool) {
        let Some(made) = self.with_run(|run| {
            let mut out = Vec::new();
            if detail {
                write_detail(run, &self.table, &mut out)
                    .map(|()| gettext("The detail file is saved."))
                    .map_err(|e| e.to_string())
            } else {
                let copies: usize = run.groups.iter().map(|group| group.copies.len()).sum();
                write_values(run, &self.table, &mut out)
                    .map(|count| {
                        let mut text = gettext_f(
                            "{count} values were saved. In MyLongboxDB, choose Update Values \
                             from a File and pick the file; it shows what will be added before \
                             anything is.",
                            &[("count", &count.to_string())],
                        );
                        if count < copies {
                            text.push_str("\n\n");
                            text.push_str(&gettext_f(
                                "{count} copies were left out: not ticked, waiting for a \
                                 signer's premium, or with no price yet. The detail file lists \
                                 every copy and why.",
                                &[("count", &(copies - count).to_string())],
                            ));
                        }
                        text
                    })
                    .map_err(|e| e.to_string())
            }
            .map(|text| (out, text))
        }) else {
            return;
        };
        let (bytes, text) = match made {
            Ok(made) => made,
            Err(why) => {
                (self.emit)(ValuesMsg::Saved(Err(why)));
                return;
            }
        };
        let name = format!(
            "mylongboxdb-values-{}{}.csv",
            if detail { "detail-" } else { "" },
            today()
        );
        let dialog = gtk::FileDialog::builder()
            .title(if detail {
                gettext("Save the Detail File")
            } else {
                gettext("Save the Values File")
            })
            .modal(true)
            .initial_name(name)
            .build();
        let emit = self.emit.clone();
        dialog.save(Some(ctx.window), None::<&gio::Cancellable>, move |picked| {
            let file = match picked {
                Ok(file) => file,
                Err(e) if e.matches(gtk::DialogError::Dismissed) => return,
                Err(e) => {
                    emit(ValuesMsg::Saved(Err(e.to_string())));
                    return;
                }
            };
            glib::spawn_future_local(async move {
                let result = file
                    .replace_contents_future(
                        bytes,
                        None,
                        false,
                        gio::FileCreateFlags::REPLACE_DESTINATION,
                    )
                    .await
                    .map(|_| text)
                    .map_err(|(_, e)| e.to_string());
                emit(ValuesMsg::Saved(result));
            });
        });
    }

    pub fn update(&mut self, msg: ValuesMsg, ctx: &mut Ctx<'_>) {
        match msg {
            ValuesMsg::Open => {
                let filter = gtk::FileFilter::new();
                filter.set_name(Some(&gettext("MyLongboxDB export")));
                filter.add_suffix("zip");
                filter.add_suffix("csv");
                let filters = gio::ListStore::new::<gtk::FileFilter>();
                filters.append(&filter);
                let dialog = gtk::FileDialog::builder()
                    .title(gettext("Open a MyLongboxDB Export"))
                    .modal(true)
                    .filters(&filters)
                    .default_filter(&filter)
                    .build();
                let emit = self.emit.clone();
                dialog.open(Some(ctx.window), None::<&gio::Cancellable>, move |picked| {
                    if let Ok(file) = picked {
                        emit(ValuesMsg::Picked(file));
                    }
                });
            }
            ValuesMsg::Picked(file) => {
                let Some(path) = file.path() else {
                    ctx.toast(&gettext("The file could not be opened."));
                    return;
                };
                // Only the archive's collection.csv is read; its photos
                // are left where they are.
                let job = gio::spawn_blocking(move || {
                    let opened = std::fs::File::open(&path).map_err(|e| e.to_string())?;
                    match values::read_export(std::io::BufReader::new(opened)) {
                        Err(values::CollectionError::NotAnExport) => {
                            let bytes = read_limited(&path)?;
                            values::read_csv(&bytes).map_err(|e| e.to_string())
                        }
                        other => other.map_err(|e| e.to_string()),
                    }
                });
                let emit = self.emit.clone();
                glib::spawn_future_local(async move {
                    let read = job
                        .await
                        .unwrap_or_else(|_| Err(gettext("the file could not be read")));
                    emit(ValuesMsg::Read(read));
                });
            }
            ValuesMsg::Read(Ok(collection)) => {
                if collection.copies.is_empty() {
                    ctx.tell(
                        &gettext("No Copies to Value"),
                        &gettext("The file holds no copy that could be read."),
                    );
                    return;
                }
                self.collection = Some(collection);
                self.show(ctx.config);
            }
            ValuesMsg::Read(Err(why)) => ctx.tell(
                &gettext("Could Not Open the Export"),
                &gettext_f(
                    "{why}. Pick a full export made in MyLongboxDB, or its collection.csv.",
                    &[("why", &why)],
                ),
            ),
            ValuesMsg::Another => {
                self.collection = None;
                self.show(ctx.config);
            }
            ValuesMsg::Scope => {
                if let Some(collection) = &self.collection
                    && self.run.is_none()
                {
                    self.show_scope(collection);
                }
            }
            ValuesMsg::Start => {
                if self.sitting.is_some() {
                    return;
                }
                if self.run.is_none() {
                    let (Some(collection), Ok(scope)) = (&self.collection, self.scope()) else {
                        return;
                    };
                    let run = ValueRun::new(&collection.copies, &scope, today());
                    if run.groups.is_empty() {
                        return;
                    }
                    self.run = Some(Arc::new(Mutex::new(run)));
                    // The run now holds all of the export it needs.
                    self.collection = None;
                    self.last = None;
                    self.change(ctx, |_| ());
                    self.show(ctx.config);
                }
                self.ask(ctx, Job::Sitting(None));
            }
            ValuesMsg::Confirmed(job, Some(passphrase)) => {
                let emit = self.emit.clone();
                open_key_file(config::key_file(), passphrase, move |opened| {
                    emit(ValuesMsg::Keys(job, opened));
                });
            }
            ValuesMsg::Confirmed(job, None) => {
                let key = ctx.session.keys().and_then(|keys| keys.anthropic.clone());
                self.begin(ctx, job, key);
                self.refresh(ctx.config);
            }
            ValuesMsg::Keys(job, Ok(keys)) => {
                let key = keys.anthropic.clone();
                ctx.session.unlock(keys, true, Instant::now());
                self.begin(ctx, job, key);
                self.refresh(ctx.config);
            }
            ValuesMsg::Keys(_, Err(e)) => ctx.toast(&error_text(&e)),
            ValuesMsg::Event(event) => {
                if let Some(sitting) = &mut self.sitting {
                    match event {
                        ValueEvent::Started(index) => sitting.under_way.push(index),
                        ValueEvent::Finished { index, spent } => {
                            sitting.under_way.retain(|at| *at != index);
                            sitting.spent.add(spent);
                        }
                    }
                }
                self.show(ctx.config);
            }
            ValuesMsg::Done(summary) => {
                self.sitting = None;
                self.last = Some(summary.stopped);
                self.refresh(ctx.config);
            }
            ValuesMsg::Stop => {
                self.cancel();
                self.show(ctx.config);
            }
            ValuesMsg::RetryFailed => {
                self.change(ctx, ValueRun::retry_failed);
                self.last = None;
                self.show(ctx.config);
            }
            ValuesMsg::Discard => {
                if self.sitting.is_some() {
                    return;
                }
                let dialog = adw::AlertDialog::builder()
                    .heading(gettext("Discard This Run?"))
                    .body(gettext(
                        "Every range it found is deleted, with your ticks, ranges and answers. \
                         What it cost is not returned. Save the values file and the detail \
                         file first if you want them. The signer table is kept.",
                    ))
                    .close_response("cancel")
                    .default_response("cancel")
                    .build();
                dialog.add_responses(&[
                    ("cancel", &gettext("_Cancel")),
                    ("discard", &gettext("_Discard")),
                ]);
                dialog.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
                let emit = self.emit.clone();
                dialog.choose(
                    Some(ctx.window),
                    None::<&gio::Cancellable>,
                    move |response| {
                        if response == "discard" {
                            emit(ValuesMsg::Discarded);
                        }
                    },
                );
            }
            ValuesMsg::Discarded => {
                if self.sitting.is_some() {
                    return;
                }
                match std::fs::remove_file(run_path()) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                        ctx.toast(&gettext_f(
                            "The run could not be deleted: {why}",
                            &[("why", &e.to_string())],
                        ));
                        return;
                    }
                    _ => {}
                }
                self.run = None;
                self.last = None;
                self.open = None;
                self.root.pop_to_tag("main");
                self.show(ctx.config);
            }
            ValuesMsg::Review => {
                self.show_review();
                self.root.push_by_tag("review");
            }
            ValuesMsg::Filter => self.show_review(),
            ValuesMsg::OpenGroup(index) => {
                self.open = Some(index);
                self.show_book(index);
                self.root.push_by_tag("book");
            }
            ValuesMsg::Tick(index, include) => {
                let changed = self.change(ctx, |run| {
                    let was = run.groups.get(index).map(RunGroup::included);
                    if was != Some(include) {
                        run.include(index, include);
                    }
                    was != Some(include)
                });
                // The tick itself already shows the change; only the
                // list's total and the other page's tick are behind.
                if changed == Some(true) {
                    self.refresh(ctx.config);
                }
            }
            ValuesMsg::AskRange(index) => self.ask_range(ctx, index),
            ValuesMsg::Range(index, range) => {
                self.change(ctx, |run| run.set_range(index, range, today()));
                self.refresh(ctx.config);
            }
            ValuesMsg::AskAnswer(index) => self.ask_answer(ctx, index),
            ValuesMsg::Answer(index, answer) => {
                if self.change(ctx, |run| run.answer(index, &answer)) == Some(true) {
                    ctx.toast(&gettext(
                        "It is looked up again, with your answer, when the run next goes on.",
                    ));
                }
                self.refresh(ctx.config);
            }
            ValuesMsg::Again(index) => {
                // A lookup under way is not asked for twice.
                let under_way = self
                    .sitting
                    .as_ref()
                    .is_some_and(|sitting| sitting.under_way.contains(&index));
                if !under_way {
                    self.change(ctx, |run| run.retry(index));
                    ctx.toast(&gettext("It is looked up again when the run next goes on."));
                }
                self.refresh(ctx.config);
            }
            ValuesMsg::SignedAsSold(id, signed_as_sold) => {
                if let Ok(id) = id.parse() {
                    self.change(ctx, |run| run.set_signed_as_sold(id, signed_as_sold));
                }
            }
            ValuesMsg::SaveValues => self.save_file(ctx, false),
            ValuesMsg::SaveDetail => self.save_file(ctx, true),
            ValuesMsg::Saved(Ok(text)) => ctx.tell(&gettext("File Saved"), &text),
            ValuesMsg::Saved(Err(why)) => ctx.tell(
                &gettext("Could Not Save the File"),
                &gettext_f("Nothing was saved: {why}", &[("why", &why)]),
            ),
            ValuesMsg::Signers => {
                self.show_signers();
                self.root.push_by_tag("signers");
            }
            ValuesMsg::AskSigner(name) => {
                if self.researching.is_none() {
                    self.ask(ctx, Job::Signer(name));
                }
            }
            ValuesMsg::SignerFound(name, found, spent) => {
                self.researching = None;
                self.refresh(ctx.config);
                let cost = gettext_f(
                    "The research cost {cost}.",
                    &[("cost", &cost_dollars(spent.cost))],
                );
                match found {
                    Ok(SignerOutcome::Found(finding)) => {
                        ctx.toast(&cost);
                        let mut signer = finding.signer.clone();
                        let pages: Vec<&str> = finding
                            .used
                            .iter()
                            .filter_map(|at| finding.sources.get(*at))
                            .map(|source| source.url.as_str())
                            .collect();
                        signer.rests_on = format!(
                            "{} ({}) {}",
                            signer.rests_on,
                            confidence_label(finding.confidence),
                            pages.join(" ")
                        );
                        self.edit_signer(ctx, &name, Some(&signer));
                    }
                    Ok(SignerOutcome::NotFound { why, .. }) => ctx.tell(
                        &gettext("No Premium Found"),
                        &gettext_f(
                            "The research found nothing to set a premium for {name} by: {why}\n\n\
                             {cost} You can enter premiums yourself with Edit.",
                            &[("name", &name), ("why", &why), ("cost", &cost)],
                        ),
                    ),
                    Err(why) => ctx.tell(
                        &gettext("The Research Failed"),
                        &gettext_f("{why}\n\n{cost}", &[("why", &why), ("cost", &cost)]),
                    ),
                }
            }
            ValuesMsg::EditSigner(name) => self.edit_signer(ctx, &name, None),
            ValuesMsg::SignerSet(signer) => {
                if self.table.set(*signer) {
                    self.save_table(ctx);
                } else {
                    ctx.toast(&gettext(
                        "Nothing was changed: each low end must be no more than its high end, \
                         and no premium above a million dollars.",
                    ));
                }
                self.refresh(ctx.config);
            }
            ValuesMsg::RemoveSigner(name) => {
                self.table.remove(&name);
                self.save_table(ctx);
                self.refresh(ctx.config);
            }
        }
    }
}

/// Reads a file no larger than the largest `collection.csv` taken.
fn read_limited(path: &std::path::Path) -> Result<Vec<u8>, String> {
    use std::io::Read;

    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.take(values::MAX_CSV_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amounts_are_read_as_people_type_them() {
        assert_eq!(typed_cents("1,250"), Some(125_000));
        assert_eq!(typed_cents(" $4.50 "), Some(450));
        assert_eq!(typed_cents("0"), Some(0));
        assert_eq!(typed_cents(""), None);
        assert_eq!(typed_cents("-3"), None);
        assert_eq!(typed_cents("about 3"), None);
        assert_eq!(entry_dollars(125_000), "1250");
        assert_eq!(entry_dollars(450), "4.50");
        assert_eq!(typed_cents(&entry_dollars(123_456)), Some(123_456));
    }

    #[test]
    fn a_lookup_is_named_by_its_edition_and_condition() {
        let csv = "Copy ID,Series,Start Year,Issue Number,Variant,Printing,Grade,Grade Type\r\n\
                   0b7c2a52-3a0e-4f0e-9d1c-6f5a3d2b0001,Astonishing Robot Tales,1984,7,Rocket Cover,2,9.6,cgc\r\n\
                   0b7c2a52-3a0e-4f0e-9d1c-6f5a3d2b0002,Astonishing Robot Tales,,8,,,,\r\n";
        let collection = values::read_csv(csv.as_bytes()).unwrap();
        let facts: Vec<Facts> = collection.copies.iter().map(Facts::of).collect();
        assert_eq!(
            book_title(&facts[0]),
            "Astonishing Robot Tales (1984) #7, Rocket Cover, printing 2"
        );
        assert_eq!(condition(&facts[0]), "CGC 9.6");
        assert_eq!(book_title(&facts[1]), "Astonishing Robot Tales #8");
        assert_eq!(condition(&facts[1]), "not graded");
        assert_eq!(range_text(300, 125_000), "$3\u{2013}$1,250");
    }
}
