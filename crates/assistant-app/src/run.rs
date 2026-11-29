//! The page that shows a run as it goes: each book's state, the cost so
//! far, and a way to cancel.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use adw::prelude::*;
use assistant_core::cost::{Estimate, Price};
use assistant_core::dollars;
use assistant_core::lines::BookQuery;
use assistant_core::lookup::{
    Covers, Draft, Identity, LookupError, Settings, Spent, estimate_book, estimate_photo_book,
};
use assistant_core::queue::{Event, Item, Summary};
use assistant_core::results::{Photo, ReviewBook};

use crate::i18n::{gettext, gettext_f};

/// Where one book stands.
pub enum Status {
    Waiting,
    LookingUp,
    Done(Box<Draft>),
    Failed(LookupError),
    Skipped,
}

/// The size the app keeps photos at, for estimating a photo whose size
/// is not known.
const KEPT_PHOTO: (u32, u32) = (1067, 1600);

/// One book waiting to be looked up, with what its result keeps.
#[derive(Clone, Debug)]
pub struct Book {
    pub item: Item,
    /// How the run page names it.
    pub label: String,
    /// The owner's photos, kept with the result; the item's covers are
    /// these photos.
    pub photos: Option<(Photo, Option<Photo>)>,
    /// Each photo's size in pixels, for the estimate.
    pub sizes: Vec<(u32, u32)>,
}

impl Book {
    pub fn line(query: BookQuery) -> Self {
        Self {
            label: query.to_string(),
            item: Item::Line(query),
            photos: None,
            sizes: Vec::new(),
        }
    }

    /// A book to look up from its photos, as the series the owner chose
    /// from an earlier lookup's candidates if they did.
    pub fn photos(
        label: String,
        front: Photo,
        back: Option<Photo>,
        sizes: Vec<(u32, u32)>,
        chosen: Option<BookQuery>,
    ) -> Self {
        let covers = Covers {
            line: chosen.as_ref().map_or(1, |q| q.line),
            front: front.jpeg.clone(),
            back: back.as_ref().map(|p| p.jpeg.clone()),
            chosen,
        };
        Self {
            label,
            item: Item::Covers(covers),
            photos: Some((front, back)),
            sizes,
        }
    }

    /// What looking it up should and at most can cost.
    pub fn estimate(&self, price: &Price, settings: &Settings) -> Estimate {
        match &self.item {
            Item::Line(_) => estimate_book(price, settings),
            Item::Covers(covers) => {
                let mut sizes = self.sizes.clone();
                let photos = 1 + usize::from(covers.back.is_some());
                sizes.resize(photos, KEPT_PHOTO);
                estimate_photo_book(price, settings, &sizes)
            }
        }
    }
}

/// A run under way or finished, and what it found.
pub struct Run {
    pub books: Vec<Book>,
    pub status: Vec<Status>,
    pub spent: Spent,
    pub cancel: Arc<AtomicBool>,
    pub finished: bool,
    /// The kept result this run's one book replaces, when it looks up a
    /// candidate the owner picked.
    pub replaces: Option<usize>,
}

impl Run {
    pub fn new(books: Vec<Book>) -> Self {
        let status = books.iter().map(|_| Status::Waiting).collect();
        Self {
            books,
            status,
            spent: Spent::default(),
            cancel: Arc::new(AtomicBool::new(false)),
            finished: false,
            replaces: None,
        }
    }

    /// Takes in what happened to one book. A book just looked up is
    /// returned to be kept with its photos, this once: what is kept is
    /// the owner's to change from then on, so it is never told apart
    /// from the run's books by comparing them.
    pub fn apply(&mut self, event: Event) -> Option<ReviewBook> {
        match event {
            Event::Started(i) => self.set(i, Status::LookingUp),
            Event::Skipped(i) => self.set(i, Status::Skipped),
            Event::Finished {
                index,
                result,
                spent,
            } => {
                self.spent.add(spent);
                let found = match (&result, self.books.get(index)) {
                    (Ok(draft), Some(book)) => {
                        let draft = draft.as_ref().clone();
                        Some(match &book.photos {
                            Some((front, back)) => {
                                ReviewBook::with_photos(draft, front.clone(), back.clone())
                            }
                            None => ReviewBook::new(draft),
                        })
                    }
                    _ => None,
                };
                self.set(
                    index,
                    match result {
                        Ok(draft) => Status::Done(draft),
                        Err(e) => Status::Failed(e),
                    },
                );
                return found;
            }
        }
        None
    }

    fn set(&mut self, index: usize, status: Status) {
        if let Some(slot) = self.status.get_mut(index) {
            *slot = status;
        }
    }

    pub fn finish(&mut self, summary: &Summary) {
        self.finished = true;
        // The summary counts every request, including any whose book's
        // event was lost; it is the total.
        self.spent = summary.spent;
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// How many books closing the app now would lose: those still
    /// waiting or being looked up, none once the run has finished.
    pub fn lost_if_closed(&self) -> usize {
        if self.finished {
            return 0;
        }
        self.status
            .iter()
            .filter(|s| matches!(s, Status::Waiting | Status::LookingUp))
            .count()
    }

    /// The books that failed or were not looked up, to try again.
    pub fn unfinished(&self) -> Vec<Book> {
        self.books
            .iter()
            .zip(&self.status)
            .filter(|(_, s)| matches!(s, Status::Failed(_) | Status::Skipped))
            .map(|(q, _)| q.clone())
            .collect()
    }
}

/// A book's state in a few words.
fn describe(status: &Status) -> String {
    match status {
        Status::Waiting => gettext("Waiting"),
        Status::LookingUp => gettext("Looking up…"),
        Status::Skipped => gettext("Not looked up"),
        Status::Failed(e) => {
            // Messages from the lookup start in lowercase, to read inside
            // a sentence; here they stand alone.
            let text = e.to_string();
            let mut chars = text.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().chain(chars).collect())
                .unwrap_or_default()
        }
        Status::Done(draft) => match &draft.identity {
            Identity::Identified => {
                let filled = draft.values.iter().filter(|v| !v.text.is_empty()).count();
                let review = draft
                    .values
                    .iter()
                    .filter(|v| !v.text.is_empty() && !v.accepted)
                    .count();
                gettext_f(
                    "Found: {filled} details, {review} to look at",
                    &[
                        ("filled", &filled.to_string()),
                        ("review", &review.to_string()),
                    ],
                )
            }
            Identity::Ambiguous(candidates) => gettext_f(
                "Which series? {count} could be meant",
                &[("count", &candidates.len().to_string())],
            ),
            Identity::NotFound => gettext("No matching issue found"),
            Identity::NoSources => gettext("No reliable sources found"),
        },
    }
}

pub struct RunPage {
    pub root: adw::ToolbarView,
    list: gtk::ListBox,
    progress: gtk::Label,
    pub cancel: gtk::Button,
    pub again: gtk::Button,
    pub retry: gtk::Button,
    pub review: gtk::Button,
}

impl RunPage {
    pub fn new(header: &adw::HeaderBar) -> Self {
        let progress = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .css_classes(["heading"])
            .build();
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        let cancel = gtk::Button::builder()
            .label(gettext("_Cancel"))
            .use_underline(true)
            .halign(gtk::Align::Center)
            .css_classes(["pill"])
            .build();
        let again = gtk::Button::builder()
            .label(gettext("_Look Up More Books"))
            .use_underline(true)
            .halign(gtk::Align::Center)
            .visible(false)
            .css_classes(["pill"])
            .build();
        let retry = gtk::Button::builder()
            .label(gettext("_Try Unfinished Books Again"))
            .use_underline(true)
            .halign(gtk::Align::Center)
            .visible(false)
            .css_classes(["pill"])
            .build();
        let review = gtk::Button::builder()
            .label(gettext("_Review Results"))
            .use_underline(true)
            .halign(gtk::Align::Center)
            .visible(false)
            .css_classes(["pill", "suggested-action"])
            .build();
        let column = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(18)
            .build();
        column.append(&progress);
        column.append(&list);
        column.append(&cancel);
        column.append(&review);
        column.append(&retry);
        column.append(&again);
        let root = adw::ToolbarView::new();
        root.add_top_bar(header);
        root.set_content(Some(
            &gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .child(
                    &adw::Clamp::builder()
                        .maximum_size(640)
                        .margin_top(24)
                        .margin_bottom(24)
                        .margin_start(12)
                        .margin_end(12)
                        .child(&column)
                        .build(),
                )
                .build(),
        ));
        Self {
            root,
            list,
            progress,
            cancel,
            again,
            retry,
            review,
        }
    }

    /// Shows the run as it now stands.
    pub fn show(&self, run: &Run) {
        while let Some(row) = self.list.first_child() {
            self.list.remove(&row);
        }
        for (book, status) in run.books.iter().zip(&run.status) {
            let row = adw::ActionRow::builder()
                .title(&book.label)
                .subtitle(describe(status))
                .title_lines(1)
                .build();
            row.set_use_markup(false);
            let mark = |icon: &str, class: &str, tip: String| {
                gtk::Image::builder()
                    .icon_name(icon)
                    .css_classes([class])
                    .tooltip_text(tip)
                    .build()
            };
            match status {
                Status::LookingUp => row.add_suffix(&adw::Spinner::new()),
                Status::Done(draft) if draft.identity == Identity::Identified => row.add_suffix(
                    &mark("object-select-symbolic", "success", gettext("Looked up")),
                ),
                Status::Done(_) => row.add_suffix(&mark(
                    "dialog-warning-symbolic",
                    "warning",
                    gettext("Needs your choice"),
                )),
                Status::Failed(_) => {
                    row.add_suffix(&mark("dialog-error-symbolic", "error", gettext("Failed")))
                }
                Status::Waiting | Status::Skipped => {}
            }
            self.list.append(&row);
        }
        let done = run
            .status
            .iter()
            .filter(|s| !matches!(s, Status::Waiting | Status::LookingUp))
            .count();
        let mut cost = dollars(run.spent.cost);
        if !run.spent.cost_known {
            cost = gettext_f("{cost}, and some of it unknown", &[("cost", &cost)]);
        }
        let count = |f: fn(&Status) -> bool| run.status.iter().filter(|s| f(s)).count().to_string();
        self.progress.set_label(&if run.finished {
            gettext_f(
                "Done: {found} looked up, {failed} failed, {skipped} not looked up. Spent {cost}.",
                &[
                    ("found", &count(|s| matches!(s, Status::Done(_)))),
                    ("failed", &count(|s| matches!(s, Status::Failed(_)))),
                    ("skipped", &count(|s| matches!(s, Status::Skipped))),
                    ("cost", &cost),
                ],
            )
        } else if run.cancel.load(Ordering::Relaxed) {
            // A request already sent cannot be called back, and is paid
            // for; with web search it can take some minutes.
            gettext_f(
                "Stopping: lookups already under way finish first, and are paid for. {done} of {total} books done. Spent {cost} so far.",
                &[
                    ("done", &done.to_string()),
                    ("total", &run.books.len().to_string()),
                    ("cost", &cost),
                ],
            )
        } else {
            gettext_f(
                "{done} of {total} books done. Spent {cost} so far.",
                &[
                    ("done", &done.to_string()),
                    ("total", &run.books.len().to_string()),
                    ("cost", &cost),
                ],
            )
        });
        self.cancel.set_visible(!run.finished);
        self.cancel
            .set_sensitive(!run.cancel.load(Ordering::Relaxed));
        self.again.set_visible(run.finished);
        let found = run.status.iter().any(|s| matches!(s, Status::Done(_)));
        self.review.set_visible(run.finished && found);
        let others = run
            .status
            .iter()
            .any(|s| matches!(s, Status::Failed(_) | Status::Skipped));
        self.retry.set_visible(run.finished && others);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use assistant_core::lines::parse_lines;

    fn run(count: usize) -> Run {
        let text: Vec<String> = (1..=count).map(|n| format!("Robot Tales #{n}")).collect();
        let (queries, _) = parse_lines(&text.join("\n"), 2026);
        Run::new(queries.into_iter().map(Book::line).collect())
    }

    #[test]
    fn closing_loses_only_books_not_yet_looked_up() {
        let mut run = run(3);
        assert_eq!(run.lost_if_closed(), 3);
        run.apply(Event::Started(0));
        assert_eq!(run.lost_if_closed(), 3);
        run.apply(Event::Skipped(1));
        assert_eq!(run.lost_if_closed(), 2);
        run.finish(&Summary::default());
        assert_eq!(run.lost_if_closed(), 0);
    }

    fn found(run: &Run, index: usize, title: &str) -> Event {
        let Item::Line(query) = &run.books[index].item else {
            unreachable!("the run's books are typed lines");
        };
        let value = |key, text: &str| assistant_core::lookup::Value {
            key,
            text: text.into(),
            source: None,
            confidence: assistant_core::Confidence::High,
            note: String::new(),
            accepted: true,
        };
        Event::Finished {
            index,
            result: Ok(Box::new(Draft {
                query: query.clone(),
                identity: Identity::Identified,
                sources: Vec::new(),
                values: vec![value("series", "Robot Tales"), value("story_title", title)],
                credits: Vec::new(),
                characters: Vec::new(),
                teams: Vec::new(),
                story_arcs: Vec::new(),
                research: String::new(),
            })),
            spent: Spent::default(),
        }
    }

    /// Copies of one issue change each other's kept facts as they come
    /// in, so a kept book no longer equals the one its lookup found.
    #[test]
    fn each_looked_up_book_is_kept_once_however_its_copies_change_it() {
        let (queries, _) = parse_lines("Robot Tales #1\nRobot Tales #1\nRobot Tales #1", 2026);
        let mut run = Run::new(queries.into_iter().map(Book::line).collect());
        let mut kept: Vec<ReviewBook> = Vec::new();
        let events = [
            Event::Started(0),
            Event::Started(1),
            found(&run, 0, "The Robot Who Read Comics"),
            Event::Started(2),
            found(&run, 1, "The Robot Who Read"),
            found(&run, 2, "Robots Read"),
            Event::Skipped(7),
        ];
        for event in events {
            if let Some(book) = run.apply(event) {
                kept.push(book);
                assistant_core::copies::share(&mut kept, 2026);
            }
        }
        assert_eq!(kept.len(), 3);
        // The copies did change one another, which is what once made
        // each look new again.
        let Status::Done(first) = &run.status[0] else {
            panic!("the first book was looked up");
        };
        assert_ne!(&kept[0].draft, first.as_ref());
    }
}
