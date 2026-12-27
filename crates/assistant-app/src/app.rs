//! The window: setting up, unlocking, adding books, and running their
//! lookups, and holding the unlocked keys under the session's rules.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use adw::prelude::*;
use assistant_core::copies;
use assistant_core::cost::{Estimate, anthropic_price, dollars};
use assistant_core::lookup::{Draft, Settings as LookupSettings};
use assistant_core::queue::{self, Event, Item, RunOptions, Summary};
use assistant_core::results::{self, Photo, ReviewBook};
use assistant_core::write_export;
use assistant_keys::{ApiKey, ApiKeys, KdfParams, KeyFileError, Passphrase, save, seal};
use assistant_net::Client;
use assistant_net::anthropic::Anthropic;
use assistant_net::lookup::{AnthropicLookup, OpenRouterLookup};
use assistant_net::openrouter::{ModelInfo, OpenRouter};
use gtk::{gio, glib};
use relm4::{ComponentParts, ComponentSender, SimpleComponent};

use crate::add::AddPage;
use crate::catalogue;
use crate::config::{self, Config, ProviderChoice};
use crate::i18n::{gettext, gettext_f};
use crate::review::{List, ReviewMsg, ReviewPage};
use crate::run::{Book, Run, RunPage};
use crate::session::{Session, passphrase_problem};
use crate::setup::{self, SetupDone};
use crate::style::{self, Style};
use crate::unlock::{UnlockPage, open_key_file};
use crate::values::{Ctx, Values, ValuesMsg};

/// The current year, which bounds the dates a lookup accepts.
fn this_year() -> u16 {
    glib::DateTime::now_local()
        .map(|d| u16::try_from(d.year()).unwrap_or(2026))
        .unwrap_or(2026)
}

pub enum AppMsg {
    SetupDone(Box<SetupDone>),
    Saved(Result<ApiKeys, KeyFileError>, Config),
    Unlock,
    Unlocked(Result<ApiKeys, KeyFileError>),
    /// The window was asked to close, and whether the owner confirmed
    /// closing during a run.
    CloseRequested,
    CloseConfirmed,
    Lock,
    /// The owner pressed a key or clicked.
    Touch,
    /// A periodic look at how long the app has been idle.
    Tick,
    SetUpAgain,
    ChangePassphrase,
    NewPassphrase(Passphrase),
    PassphraseSaved(Result<(), KeyFileError>),
    Forget,
    Forgotten,
    Batch(usize),
    LookUp,
    Estimated(Option<Estimate>),
    /// The owner confirmed a run, with the passphrase if the key is saved.
    Confirmed(Option<Passphrase>),
    RunKeys(Result<ApiKeys, KeyFileError>),
    RunEvent(Event),
    RunDone(Summary),
    CancelRun,
    LookUpMore,
    ShowReview,
    ShowAdd,
    Review(ReviewMsg),
    Edited(usize, &'static str, String),
    DiscardConfirmed(usize),
    /// Look up again the books of a run that failed or were not reached.
    TryAgain,
    Export,
    /// An export was written, or not: the books in it, and how many of
    /// their values were left out because they were not ticked.
    Exported(Result<(), String>, Vec<Draft>, usize),
    /// The owner's copy of the Grand Comics Database: its dialog, the
    /// dump picked to add, the import's progress and end, and removing it.
    Catalogue,
    CatalogueFile(gio::File),
    CatalogueProgress(assistant_gcd::Step, u64),
    CatalogueAdded(Result<assistant_gcd::Imported, assistant_gcd::ImportError>),
    RemoveCatalogue,
    ShowAbout,
    Preferences,
    /// The owner picked a style.
    Style(Style),
    /// Show the pages that value a collection.
    ShowValues,
    Values(ValuesMsg),
}

/// Which work page is showing when the app is unlocked.
#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Add,
    Run,
    Review,
    Values,
}

fn results_path() -> std::path::PathBuf {
    glib::user_data_dir().join("results.json")
}

fn menu_button(menu: &gio::Menu) -> gtk::MenuButton {
    gtk::MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .menu_model(menu)
        .tooltip_text(gettext("Main Menu"))
        .build()
}

impl std::fmt::Debug for AppMsg {
    /// Names the message only: some carry keys or passphrases.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::SetupDone(_) => "SetupDone",
            Self::Saved(..) => "Saved",
            Self::Unlock => "Unlock",
            Self::Unlocked(_) => "Unlocked",
            Self::CloseRequested => "CloseRequested",
            Self::CloseConfirmed => "CloseConfirmed",
            Self::Lock => "Lock",
            Self::Touch => "Touch",
            Self::Tick => "Tick",
            Self::SetUpAgain => "SetUpAgain",
            Self::ChangePassphrase => "ChangePassphrase",
            Self::NewPassphrase(_) => "NewPassphrase",
            Self::PassphraseSaved(_) => "PassphraseSaved",
            Self::Forget => "Forget",
            Self::Forgotten => "Forgotten",
            Self::Batch(_) => "Batch",
            Self::LookUp => "LookUp",
            Self::Estimated(_) => "Estimated",
            Self::Confirmed(_) => "Confirmed",
            Self::RunKeys(_) => "RunKeys",
            Self::RunEvent(_) => "RunEvent",
            Self::RunDone(_) => "RunDone",
            Self::CancelRun => "CancelRun",
            Self::LookUpMore => "LookUpMore",
            Self::ShowReview => "ShowReview",
            Self::ShowAdd => "ShowAdd",
            Self::Review(_) => "Review",
            Self::Edited(..) => "Edited",
            Self::DiscardConfirmed(_) => "DiscardConfirmed",
            Self::TryAgain => "TryAgain",
            Self::Export => "Export",
            Self::Exported(..) => "Exported",
            Self::Catalogue => "Catalogue",
            Self::CatalogueFile(_) => "CatalogueFile",
            Self::CatalogueProgress(..) => "CatalogueProgress",
            Self::CatalogueAdded(_) => "CatalogueAdded",
            Self::RemoveCatalogue => "RemoveCatalogue",
            Self::ShowAbout => "ShowAbout",
            Self::Preferences => "Preferences",
            Self::Style(_) => "Style",
            Self::ShowValues => "ShowValues",
            Self::Values(msg) => msg.name(),
        })
    }
}

pub struct App {
    config: Config,
    session: Session,
    client: Client,
    window: adw::ApplicationWindow,
    stack: gtk::Stack,
    setup_holder: adw::Bin,
    unlock: UnlockPage,
    add: Rc<AddPage>,
    run_page: RunPage,
    run: Option<Run>,
    review: ReviewPage,
    review_button: gtk::Button,
    values: Values,
    /// Looked-up books kept until exported.
    results: Vec<ReviewBook>,
    view: View,
    /// The result a pending lookup of a picked candidate replaces.
    replacing: Option<usize>,
    /// The books waiting for the owner to confirm their run.
    pending: Vec<Book>,
    /// The owner's copy of the Grand Comics Database, if they added one,
    /// which lookups ask before the web.
    catalog: Option<Arc<assistant_gcd::Catalog>>,
    /// An import of a GCD dump under way, with its progress dialog.
    importing: Option<catalogue::Progress>,
    toasts: adw::ToastOverlay,
    /// Whether the books kept from before have been pointed out, which
    /// happens once, on the first work page shown.
    told_waiting: Cell<bool>,
    /// Set once the window may close; until then closing it asks the
    /// update first, which asks the owner during a run.
    closing: Rc<Cell<bool>>,
    sender: ComponentSender<Self>,
}

impl App {
    /// Shows `text` briefly. It is plain text, not markup: it can quote
    /// error messages and file contents, whose `<` or `&` must show as
    /// written.
    fn toast(&self, text: &str) {
        self.toasts
            .add_toast(adw::Toast::builder().title(text).use_markup(false).build());
    }

    fn show_setup(&self) {
        let sender = self.sender.clone();
        let nav = setup::build(self.client.clone(), this_year(), move |done| {
            sender.input(AppMsg::SetupDone(Box::new(done)));
        });
        self.setup_holder.set_child(Some(&nav));
        self.stack.set_visible_child_name("setup");
    }

    fn show_unlock(&self) {
        self.unlock.show_problem(None);
        self.unlock.busy(false);
        self.stack.set_visible_child_name("unlock");
        self.unlock.entry.grab_focus();
    }

    /// The work page the owner was on.
    fn show_work(&self) {
        match (self.view, &self.run) {
            (View::Run, Some(run)) => {
                self.run_page.show(run);
                self.stack.set_visible_child_name("run");
            }
            (View::Review, _) if !self.results.is_empty() => {
                self.review.show_list(&self.results);
                self.stack.set_visible_child_name("review");
            }
            (View::Values, _) => {
                self.values.show(&self.config);
                self.stack.set_visible_child_name("values");
            }
            _ => self.stack.set_visible_child_name("add"),
        }
        self.setup_holder.set_child(None::<&gtk::Widget>);
        if !self.told_waiting.replace(true) && self.view == View::Add {
            self.tell_waiting();
        }
    }

    /// Says how many looked-up books were kept from before, as the
    /// Review button alone is easy to miss on opening the app.
    fn tell_waiting(&self) {
        let count = self.results.len();
        let text = match count {
            0 => return,
            1 => gettext("1 looked-up book from before is waiting for review"),
            _ => gettext_f(
                "{count} looked-up books from before are waiting for review",
                &[("count", &count.to_string())],
            ),
        };
        let toast = adw::Toast::builder()
            .title(text)
            .use_markup(false)
            .button_label(gettext("Review"))
            .timeout(10)
            .build();
        let sender = self.sender.clone();
        toast.connect_button_clicked(move |_| sender.input(AppMsg::ShowReview));
        self.toasts.add_toast(toast);
    }

    /// Works out the pending books' cost, then asks the owner to confirm.
    fn ask_to_run(&self) {
        let settings = self.lookup_settings();
        let books = self.pending.clone();
        let estimate = move |price: &assistant_core::cost::Price| {
            books.iter().fold(Estimate::default(), |sum, b| {
                sum.plus(b.estimate(price, &settings))
            })
        };
        match self.config.provider {
            Some(ProviderChoice::OpenRouter) => {
                let Some(key) = self.session.key(ProviderChoice::OpenRouter).cloned() else {
                    return;
                };
                let (client, model) = (self.client.clone(), self.config.model.clone());
                let job = gio::spawn_blocking(move || {
                    OpenRouter::new(&client, &key)
                        .models(&AtomicBool::new(false))
                        .ok()
                        .and_then(|models| models.into_iter().find(|m| m.id == model))
                        .and_then(|m| m.price())
                        .map(|price| estimate(&price))
                });
                let sender = self.sender.clone();
                glib::spawn_future_local(async move {
                    sender.input(AppMsg::Estimated(job.await.ok().flatten()));
                });
            }
            _ => {
                let estimate = anthropic_price(&self.config.model).map(|price| estimate(&price));
                self.confirm_run(estimate);
            }
        }
    }

    /// The other copies of book `i`'s issue, with their places.
    fn copies_of(&self, i: usize) -> Vec<(usize, &ReviewBook)> {
        copies::others(&self.results, i, this_year())
            .into_iter()
            .map(|n| (n, &self.results[n]))
            .collect()
    }

    /// Shows book `i`'s page again after a change, if it is open.
    fn refresh_open_book(&self, i: usize) {
        if let Some(book) = self.results.get(i) {
            let joined = copies::joined(&self.results, i, this_year());
            self.review
                .refresh_book(i, book, &self.copies_of(i), joined);
        }
    }

    fn save_results(&self) {
        if let Err(e) = results::save(&results_path(), &self.results) {
            self.toast(&gettext_f(
                "The looked-up books could not be saved: {why}",
                &[("why", &e.to_string())],
            ));
        }
        self.review.show_list(&self.results);
        self.review_button.set_visible(!self.results.is_empty());
    }

    fn edit_value(&self, index: usize, key: &'static str, typed: Option<&str>) {
        let Some(book) = self.results.get(index) else {
            return;
        };
        let Some(field) = assistant_core::lookup::spec(key) else {
            return;
        };
        let shown = match typed {
            Some(typed) => typed.to_owned(),
            None => crate::review::shown_value(
                key,
                book.draft.value(key).map_or("", |v| v.text.as_str()),
            ),
        };
        // A few sentences are edited as a paragraph, the rest on a line.
        let (editor, focus, text): (gtk::Widget, gtk::Widget, Box<dyn Fn() -> String>) =
            if field.kind == assistant_core::lookup::Kind::LongText {
                let view = gtk::TextView::builder()
                    .wrap_mode(gtk::WrapMode::WordChar)
                    .accepts_tab(false)
                    .top_margin(8)
                    .bottom_margin(8)
                    .left_margin(8)
                    .right_margin(8)
                    .build();
                view.buffer().set_text(&shown);
                // Wide enough that a paragraph reads as one.
                let frame = gtk::Frame::builder()
                    .width_request(520)
                    .child(
                        &gtk::ScrolledWindow::builder()
                            .min_content_height(200)
                            .hscrollbar_policy(gtk::PolicyType::Never)
                            .child(&view)
                            .build(),
                    )
                    .build();
                let buffer = view.buffer();
                (
                    frame.upcast(),
                    view.upcast(),
                    Box::new(move || {
                        buffer
                            .text(&buffer.start_iter(), &buffer.end_iter(), false)
                            .to_string()
                    }),
                )
            } else {
                let entry = adw::EntryRow::builder()
                    .title(gettext(field.label))
                    .activates_default(true)
                    .build();
                entry.set_text(&shown);
                let list = gtk::ListBox::builder()
                    .selection_mode(gtk::SelectionMode::None)
                    .css_classes(["boxed-list"])
                    .build();
                list.append(&entry);
                (
                    list.upcast(),
                    entry.clone().upcast(),
                    Box::new(move || entry.text().to_string()),
                )
            };
        let dialog = adw::AlertDialog::builder()
            .heading(gettext_f(
                "Edit {field}",
                &[("field", &gettext(field.label))],
            ))
            .body(crate::review::field_help(key))
            .extra_child(&editor)
            .close_response("cancel")
            .default_response("save")
            .build();
        dialog.set_property("focus-widget", &focus);
        dialog.add_responses(&[("cancel", &gettext("_Cancel")), ("save", &gettext("_Save"))]);
        dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
        let sender = self.sender.clone();
        dialog.choose(
            Some(&self.window),
            None::<&gio::Cancellable>,
            move |response| {
                if response == "save" {
                    sender.input(AppMsg::Edited(index, key, text()));
                }
            },
        );
    }

    /// Asks before closing while `remaining` books are still to be looked
    /// up, as they would be lost.
    fn confirm_close(&self, remaining: usize) {
        let body = if remaining == 1 {
            gettext(
                "One book is still being looked up. It is lost if you close now, with what its \
                 lookup has cost so far. Books already looked up are kept for review.",
            )
        } else {
            gettext_f(
                "{count} books are still waiting or being looked up. They are lost if you close \
                 now, with what the lookup under way has cost so far. Books already looked up \
                 are kept for review.",
                &[("count", &remaining.to_string())],
            )
        };
        let dialog = adw::AlertDialog::builder()
            .heading(gettext("Stop Looking Up?"))
            .body(body)
            .close_response("cancel")
            .default_response("cancel")
            .build();
        dialog.add_responses(&[
            ("cancel", &gettext("_Keep Looking Up")),
            ("close", &gettext("_Close Anyway")),
        ]);
        dialog.set_response_appearance("close", adw::ResponseAppearance::Destructive);
        let sender = self.sender.clone();
        dialog.choose(
            Some(&self.window),
            None::<&gio::Cancellable>,
            move |response| {
                if response == "close" {
                    sender.input(AppMsg::CloseConfirmed);
                }
            },
        );
    }

    /// Asks before closing while values are being looked up: the
    /// lookups under way would be paid for and lost.
    fn confirm_close_valuing(&self) {
        let dialog = adw::AlertDialog::builder()
            .heading(gettext("Stop Looking Up?"))
            .body(gettext(
                "Values are still being looked up. The lookups under way are lost if you close \
                 now, with what they have cost so far. Every finished lookup is kept, and the \
                 run can go on next time.",
            ))
            .close_response("cancel")
            .default_response("cancel")
            .build();
        dialog.add_responses(&[
            ("cancel", &gettext("_Keep Looking Up")),
            ("close", &gettext("_Close Anyway")),
        ]);
        dialog.set_response_appearance("close", adw::ResponseAppearance::Destructive);
        let sender = self.sender.clone();
        dialog.choose(
            Some(&self.window),
            None::<&gio::Cancellable>,
            move |response| {
                if response == "close" {
                    sender.input(AppMsg::CloseConfirmed);
                }
            },
        );
    }

    /// Closes the window without asking again.
    fn close_now(&self) {
        self.closing.set(true);
        self.window.close();
    }

    fn confirm_discard(&self, index: usize) {
        let dialog = adw::AlertDialog::builder()
            .heading(gettext("Discard This Book?"))
            .body(gettext(
                "Its looked-up details are deleted. Looking it up again costs as much again.",
            ))
            .close_response("cancel")
            .build();
        dialog.add_responses(&[
            ("cancel", &gettext("_Cancel")),
            ("discard", &gettext("_Discard")),
        ]);
        dialog.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
        let sender = self.sender.clone();
        dialog.choose(
            Some(&self.window),
            None::<&gio::Cancellable>,
            move |response| {
                if response == "discard" {
                    sender.input(AppMsg::DiscardConfirmed(index));
                }
            },
        );
    }

    fn review_msg(&mut self, msg: ReviewMsg) {
        match msg {
            ReviewMsg::Open(i) => {
                if let Some(book) = self.results.get(i) {
                    let joined = copies::joined(&self.results, i, this_year());
                    self.review.show_book(i, book, &self.copies_of(i), joined);
                }
            }
            ReviewMsg::Include(i, on) => {
                if let Some(book) = self.results.get_mut(i) {
                    book.included =
                        on && book.draft.identity == assistant_core::lookup::Identity::Identified;
                    self.save_results();
                }
            }
            ReviewMsg::Grade(i, text) => {
                let Some(book) = self.results.get_mut(i) else {
                    return;
                };
                match text.trim() {
                    "" => book.copy.grade = None,
                    typed => match assistant_core::Grade::parse(typed) {
                        Some(grade) => book.copy.grade = Some(grade),
                        None => {
                            self.toast(&gettext(
                                "Grades run from 0.5 to 10.0, in tenths, such as 9.4",
                            ));
                            return;
                        }
                    },
                }
                self.save_results();
            }
            ReviewMsg::GradedBy(i, grader) => {
                if let Some(book) = self.results.get_mut(i) {
                    book.copy.grade_type = grader;
                    self.save_results();
                }
            }
            ReviewMsg::Certificate(i, text) => {
                if let Some(book) = self.results.get_mut(i) {
                    book.copy.cert_number = results::cert_number(&text);
                    self.save_results();
                }
            }
            ReviewMsg::Reviewed(i, on) => {
                if let Some(book) = self.results.get_mut(i) {
                    book.reviewed = on;
                    self.save_results();
                }
            }
            // A tick among a copy's issue facts ticks them in every copy.
            ReviewMsg::AcceptValue(i, key, on) => {
                let ticked = copies::change(&mut self.results, i, this_year(), |d| {
                    let value = d.values.iter_mut().find(|v| v.key == key)?;
                    value.accepted = on && !value.text.is_empty();
                    Some(())
                });
                if ticked.flatten().is_some() {
                    self.save_results();
                    // Whether its variant is ticked decides which copies
                    // the export gives one edition, which the page says.
                    if key == "variant" {
                        self.refresh_open_book(i);
                    }
                }
            }
            ReviewMsg::AcceptEntry(i, list, n, on) => {
                let ticked = copies::change(&mut self.results, i, this_year(), |d| {
                    let entry = match list {
                        List::Credits => d.credits.get_mut(n),
                        List::Characters => d.characters.get_mut(n),
                        List::Teams => d.teams.get_mut(n),
                        List::Arcs => d.story_arcs.get_mut(n),
                    }?;
                    entry.accepted = on;
                    Some(())
                });
                if ticked.flatten().is_some() {
                    self.save_results();
                }
            }
            ReviewMsg::Apart(i, apart) => {
                if let Some(book) = self.results.get_mut(i) {
                    book.apart = apart;
                    copies::share(&mut self.results, this_year());
                    self.save_results();
                    self.refresh_open_book(i);
                }
            }
            ReviewMsg::Edit(i, key) => self.edit_value(i, key, None),
            ReviewMsg::Discard(i) => self.confirm_discard(i),
            ReviewMsg::Choose(i, n) => {
                let chosen = self.results.get(i).and_then(|b| match &b.draft.identity {
                    assistant_core::lookup::Identity::Ambiguous(candidates) => {
                        candidates.get(n).map(|c| {
                            let query = assistant_core::lookup::choose(&b.draft.query, c);
                            // A book from photos is looked up from them
                            // again, so their reading and its edition come
                            // along.
                            match &b.front {
                                Some(front) => Book::photos(
                                    query.to_string(),
                                    front.clone(),
                                    b.back.clone(),
                                    Vec::new(),
                                    Some(query),
                                ),
                                None => Book::line(query),
                            }
                        })
                    }
                    _ => None,
                });
                if let Some(book) = chosen {
                    self.pending = vec![book];
                    self.replacing = Some(i);
                    self.ask_to_run();
                }
            }
        }
    }

    /// The dialog for the owner's copy of the Grand Comics Database: what
    /// it is and how to get it, or what the copy holds, with the choice to
    /// add, replace, or remove it.
    fn show_catalogue(&self) {
        if self.importing.is_some() {
            return;
        }
        let about = self.catalog.as_ref().map(|c| c.about());
        let how = gettext(
            "Download the SQLite data dump from comics.org/download (a free account is needed), \
             then choose the zip or the .db file here. Reading it takes a minute or two and needs \
             about 9 GB free while it runs; the app keeps a 1.2 GB index of it. For each book \
             looked up, the record of that issue is sent with the lookup; nothing else in your \
             copy leaves your computer. The data is the Grand Comics Database's, shared under \
             the CC BY-SA 4.0 license.",
        );
        let body = match &about {
            Some(about) => format!("{}\n\n{how}", catalogue::described(about)),
            None => format!(
                "{}\n\n{how}",
                gettext(
                    "Lookups can check your own copy of the Grand Comics Database before they \
                     search the web, for each issue's editions, dates, prices, credits, and \
                     characters.",
                )
            ),
        };
        let dialog = adw::AlertDialog::builder()
            .heading(gettext("Grand Comics Database"))
            .body(body)
            .close_response("close")
            .default_response("choose")
            .build();
        dialog.add_response("close", &gettext("_Close"));
        if about.is_some() {
            dialog.add_response("remove", &gettext("_Remove…"));
            dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
            dialog.add_response("choose", &gettext("Choose a _Newer File…"));
        } else {
            dialog.add_response("choose", &gettext("_Choose File…"));
            dialog.set_response_appearance("choose", adw::ResponseAppearance::Suggested);
        }
        let (sender, window) = (self.sender.clone(), self.window.clone());
        dialog.choose(
            Some(&self.window),
            None::<&gio::Cancellable>,
            move |response| match response.as_str() {
                "choose" => catalogue::pick(&window, move |file| {
                    sender.input(AppMsg::CatalogueFile(file));
                }),
                "remove" => confirm_remove_catalogue(&window, sender),
                _ => {}
            },
        );
    }

    /// Starts reading the dump the owner picked, showing its progress.
    fn add_catalogue(&mut self, file: &gio::File) {
        if self.importing.is_some() {
            return;
        }
        let Some(path) = file.path() else {
            self.toast(&gettext("The file could not be opened."));
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.importing = Some(catalogue::Progress::new(&self.window, cancel.clone()));
        let (progress, done) = (
            self.sender.input_sender().clone(),
            self.sender.input_sender().clone(),
        );
        let started = catalogue::import(
            path,
            cancel,
            move |step, count| progress.emit(AppMsg::CatalogueProgress(step, count)),
            move |result| done.emit(AppMsg::CatalogueAdded(result)),
        );
        if let Err(e) = started {
            if let Some(progress) = self.importing.take() {
                progress.close();
            }
            self.toast(&gettext_f(
                "The Grand Comics Database could not be added: {why}",
                &[("why", &e.to_string())],
            ));
        }
    }

    /// Tells the owner something in a dialog of its own, for what should
    /// not slip by as a toast.
    fn tell(&self, heading: &str, body: &str) {
        let dialog = adw::AlertDialog::builder()
            .heading(heading)
            .body(body)
            .close_response("close")
            .build();
        dialog.add_response("close", &gettext("_Close"));
        dialog.present(Some(&self.window));
    }

    /// Asks where to save the included books as a MyLongboxDB export,
    /// once every one of them would import.
    fn export(&self) {
        let year = this_year();
        let included: Vec<&ReviewBook> = self.results.iter().filter(|b| b.included).collect();
        let mut refused = Vec::new();
        let mut books = Vec::new();
        for b in &included {
            let Some(book) = b.book(year) else {
                continue;
            };
            if let Some(problem) = book.problems().into_iter().next() {
                refused.push(format!("{}: {problem}", b.draft.query));
            }
            books.push(book);
        }
        if books.is_empty() {
            return;
        }
        if !refused.is_empty() {
            self.tell(
                &gettext("Some Books Would Not Import"),
                &gettext_f(
                    "Correct these books, or leave them out of the export:\n\n{books}",
                    &[("books", &refused.join("\n"))],
                ),
            );
            return;
        }
        let drafts: Vec<Draft> = included.iter().map(|b| b.draft.clone()).collect();
        let unticked = drafts.iter().map(Draft::unaccepted).sum();
        let name = glib::DateTime::now_local()
            .and_then(|d| d.format("%Y-%m-%d"))
            .map_or_else(
                |_| "mylongboxdb-assistant.zip".to_owned(),
                |date| format!("mylongboxdb-assistant-{date}.zip"),
            );
        let dialog = gtk::FileDialog::builder()
            .title(gettext("Export"))
            .modal(true)
            .initial_name(name)
            .build();
        let sender = self.sender.clone();
        dialog.save(
            Some(&self.window),
            None::<&gio::Cancellable>,
            move |picked| {
                let file = match picked {
                    Ok(file) => file,
                    Err(e) if e.matches(gtk::DialogError::Dismissed) => return,
                    Err(e) => {
                        sender.input(AppMsg::Exported(Err(e.to_string()), Vec::new(), 0));
                        return;
                    }
                };
                glib::spawn_future_local(async move {
                    let written = gio::spawn_blocking(move || {
                        let mut out = std::io::Cursor::new(Vec::new());
                        write_export(&books, &mut out)
                            .map(|()| out.into_inner())
                            .map_err(|e| e.to_string())
                    })
                    .await
                    .unwrap_or_else(|_| Err(gettext("the export could not be made")));
                    let result = match written {
                        Ok(bytes) => file
                            .replace_contents_future(
                                bytes,
                                None,
                                false,
                                gio::FileCreateFlags::REPLACE_DESTINATION,
                            )
                            .await
                            .map(|_| ())
                            .map_err(|(_, e)| e.to_string()),
                        Err(why) => Err(why),
                    };
                    sender.input(AppMsg::Exported(result, drafts, unticked));
                });
            },
        );
    }

    fn lookup_settings(&self) -> LookupSettings {
        LookupSettings::balanced(this_year())
    }

    /// Asks the owner to confirm a run at its estimated cost, and for the
    /// passphrase when the key is saved.
    fn confirm_run(&self, estimate: Option<Estimate>) {
        let count = self.pending.len();
        let cost = match estimate {
            Some(e) => gettext_f(
                "With {model}, this should cost about {likely}, and at most {most}, \
                 web searches included.",
                &[
                    ("model", &self.config.model),
                    ("likely", &dollars(e.likely)),
                    ("most", &dollars(e.most)),
                ],
            ),
            None => gettext_f(
                "The cost with {model} is not known in advance.",
                &[("model", &self.config.model)],
            ),
        };
        let heading = if count == 1 {
            gettext("Look Up 1 Book?")
        } else {
            gettext_f("Look Up {count} Books?", &[("count", &count.to_string())])
        };
        let sender = self.sender.clone();
        confirm_spend(
            &self.window,
            &heading,
            &cost,
            &gettext("_Look Up"),
            self.session.is_saved(),
            None,
            move |passphrase| sender.input(AppMsg::Confirmed(passphrase)),
        );
    }

    /// Starts looking up the pending books with `keys`, on threads of
    /// their own; their progress comes back as messages.
    fn start_run(&mut self, keys: &ApiKeys) {
        let Some(provider) = self.config.provider else {
            return;
        };
        let key: Option<ApiKey> = match provider {
            ProviderChoice::Anthropic => keys.anthropic.clone(),
            ProviderChoice::OpenRouter => keys.openrouter.clone(),
        };
        let Some(key) = key else {
            self.toast(&gettext(
                "There is no key for this provider; set the app up again.",
            ));
            return;
        };
        let books = std::mem::take(&mut self.pending);
        let queries: Vec<Item> = books.iter().map(|b| b.item.clone()).collect();
        // Books looked up before, whose further copies need only their
        // editions found.
        let known: Vec<Draft> = self
            .results
            .iter()
            .filter(|b| !b.apart)
            .map(|b| b.draft.clone())
            .collect();
        let mut run = Run::new(books);
        run.replaces = self.replacing.take();
        let cancel = run.cancel.clone();
        self.run = Some(run);
        self.view = View::Run;
        self.show_work();
        let options = RunOptions {
            batch: self.config.batch,
            ..RunOptions::new(self.lookup_settings())
        };
        let client = self.client.clone();
        let model = self.config.model.clone();
        let input = self.sender.input_sender().clone();
        let catalog = self.catalog.clone();
        gio::spawn_blocking(move || {
            let emit = |event: Event| input.emit(AppMsg::RunEvent(event));
            let catalog = catalog
                .as_deref()
                .map(|c| c as &dyn assistant_core::lookup::Catalog);
            let summary = match provider {
                ProviderChoice::Anthropic => {
                    let provider = AnthropicLookup {
                        api: Anthropic::new(&client, &key),
                        model,
                    };
                    queue::run(
                        &provider, catalog, &known, &queries, &options, &cancel, &emit,
                    )
                }
                ProviderChoice::OpenRouter => {
                    // Prices are not needed: OpenRouter reports what each
                    // request cost.
                    let provider = OpenRouterLookup {
                        api: OpenRouter::new(&client, &key),
                        model: ModelInfo {
                            name: model.clone(),
                            id: model,
                            image_input: true,
                            structured_outputs: true,
                            tools: true,
                            prompt_price: None,
                            completion_price: None,
                            image_price: None,
                            web_search_price: None,
                        },
                    };
                    queue::run(
                        &provider, catalog, &known, &queries, &options, &cancel, &emit,
                    )
                }
            };
            if let Ok(summary) = summary {
                input.emit(AppMsg::RunDone(summary));
            }
        });
    }

    /// The page the app starts on, or returns to after locking.
    fn show_start(&self) {
        if self.config.provider.is_none() {
            self.show_setup();
        } else if config::key_file().exists() {
            self.show_unlock();
        } else {
            self.show_setup();
        }
    }

    fn action(&self, name: &str, msg: fn() -> AppMsg) {
        let action = gio::SimpleAction::new(name, None);
        let sender = self.sender.clone();
        action.connect_activate(move |_, _| sender.input(msg()));
        self.window.add_action(&action);
    }

    /// Asks for a new passphrase twice.
    fn ask_new_passphrase(&self) {
        let first = adw::PasswordEntryRow::builder()
            .title(gettext("New passphrase"))
            .activates_default(true)
            .build();
        let second = adw::PasswordEntryRow::builder()
            .title(gettext("New passphrase again"))
            .activates_default(true)
            .build();
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        list.append(&first);
        list.append(&second);
        let dialog = adw::AlertDialog::builder()
            .heading(gettext("Change Passphrase"))
            .body(gettext("At least 12 characters, typed twice."))
            .extra_child(&list)
            .focus_widget(&first)
            .close_response("cancel")
            .default_response("change")
            .build();
        dialog.add_responses(&[
            ("cancel", &gettext("_Cancel")),
            ("change", &gettext("C_hange")),
        ]);
        dialog.set_response_appearance("change", adw::ResponseAppearance::Suggested);
        dialog.set_response_enabled("change", false);
        // Change is offered only for a passphrase long enough and typed
        // the same twice, so nothing else can be submitted.
        let ready = {
            let (first, second, dialog) = (first.clone(), second.clone(), dialog.downgrade());
            move || {
                let (a, b) = (first.text(), second.text());
                if let Some(dialog) = dialog.upgrade() {
                    dialog
                        .set_response_enabled("change", passphrase_problem(&a).is_none() && a == b);
                }
            }
        };
        {
            let ready = ready.clone();
            first.connect_changed(move |_| ready());
        }
        second.connect_changed(move |_| ready());
        let sender = self.sender.clone();
        dialog.choose(
            Some(&self.window),
            None::<&gio::Cancellable>,
            move |response| {
                let text = first.text().to_string();
                first.set_text("");
                second.set_text("");
                if response == "change"
                    && let Some(passphrase) = Passphrase::new(text)
                {
                    sender.input(AppMsg::NewPassphrase(passphrase));
                }
            },
        );
    }

    fn confirm_forget(&self) {
        let dialog = adw::AlertDialog::builder()
            .heading(gettext("Remove the Saved Key?"))
            .body(gettext(
                "The encrypted key file is deleted, and you set the app up again with a key. \
                 The key itself stays valid at your provider until you revoke it there.",
            ))
            .close_response("cancel")
            .build();
        dialog.add_responses(&[
            ("cancel", &gettext("_Cancel")),
            ("remove", &gettext("_Remove")),
        ]);
        dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
        let sender = self.sender.clone();
        dialog.choose(
            Some(&self.window),
            None::<&gio::Cancellable>,
            move |response| {
                if response == "remove" {
                    sender.input(AppMsg::Forgotten);
                }
            },
        );
    }

    /// Seals `keys` under `passphrase` and saves them, off the window's
    /// thread; `then` gets the outcome on it.
    fn seal_and_save(
        keys: ApiKeys,
        passphrase: Passphrase,
        then: impl FnOnce(Result<ApiKeys, KeyFileError>) + 'static,
    ) {
        let job = gio::spawn_blocking(move || {
            let bytes = seal(&keys, &passphrase, KdfParams::DEFAULT)?;
            save(&config::key_file(), &bytes)?;
            Ok(keys)
        });
        glib::spawn_future_local(async move {
            then(job.await.unwrap_or(Err(KeyFileError::CannotOpen)));
        });
    }
}

/// Asks the owner to confirm something that costs money, saying what it
/// should cost, and for the passphrase when the key is saved. `extra`
/// is a row of choices shown above the passphrase. `then` is given the
/// passphrase typed, if one was asked for.
pub fn confirm_spend(
    window: &adw::ApplicationWindow,
    heading: &str,
    cost: &str,
    go: &str,
    saved: bool,
    extra: Option<&gtk::Widget>,
    then: impl FnOnce(Option<Passphrase>) + 'static,
) {
    let body = if saved {
        gettext_f("{cost} Type your passphrase to start.", &[("cost", cost)])
    } else {
        cost.to_owned()
    };
    let dialog = adw::AlertDialog::builder()
        .heading(heading)
        .body(body)
        .close_response("cancel")
        .default_response("go")
        .build();
    dialog.add_responses(&[("cancel", &gettext("_Cancel")), ("go", go)]);
    dialog.set_response_appearance("go", adw::ResponseAppearance::Suggested);
    let entry = adw::PasswordEntryRow::builder()
        .title(gettext("Passphrase"))
        .activates_default(true)
        .build();
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    if let Some(extra) = extra {
        list.append(extra);
    }
    if saved {
        list.append(&entry);
        dialog.set_property("focus-widget", &entry);
        dialog.set_response_enabled("go", false);
        let weak = dialog.downgrade();
        entry.connect_changed(move |e| {
            if let Some(dialog) = weak.upgrade() {
                dialog.set_response_enabled("go", !e.text().is_empty());
            }
        });
    }
    if saved || extra.is_some() {
        dialog.set_extra_child(Some(&list));
    }
    dialog.choose(Some(window), None::<&gio::Cancellable>, move |response| {
        let text = entry.text().to_string();
        entry.set_text("");
        if response != "go" {
            return;
        }
        then(if saved { Passphrase::new(text) } else { None });
    });
}

/// Asks before the owner's copy of the Grand Comics Database is deleted.
fn confirm_remove_catalogue(window: &adw::ApplicationWindow, sender: ComponentSender<App>) {
    let dialog = adw::AlertDialog::builder()
        .heading(gettext("Remove Your Copy of the Grand Comics Database?"))
        .body(gettext(
            "Its index is deleted, and lookups search the web alone. You can add it again \
             from the dump at any time.",
        ))
        .close_response("cancel")
        .build();
    dialog.add_responses(&[
        ("cancel", &gettext("_Cancel")),
        ("remove", &gettext("_Remove")),
    ]);
    dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
    dialog.choose(Some(window), None::<&gio::Cancellable>, move |response| {
        if response == "remove" {
            sender.input(AppMsg::RemoveCatalogue);
        }
    });
}

/// A key file error as a sentence for the owner.
pub fn error_text(error: &KeyFileError) -> String {
    match error {
        KeyFileError::CannotOpen => gettext("The passphrase is wrong, or the key file is damaged."),
        KeyFileError::NewerVersion => {
            gettext("The key file was saved by a newer version of the app.")
        }
        KeyFileError::NoRandomness => gettext("The system could not supply random numbers."),
        // Messages the app made itself, such as a passphrase too short.
        KeyFileError::Io(e) if e.kind() == std::io::ErrorKind::Other => e.to_string(),
        KeyFileError::Io(e) => gettext_f(
            "The key file could not be read or saved: {why}",
            &[("why", &e.to_string())],
        ),
    }
}

/// Which of the limits the app puts on itself at startup the kernel
/// enforces. The Flatpak sandbox holds either way; these are a second
/// wall, and the owner is told when part of it is missing.
pub struct Protections {
    pub files: assistant_sandbox::Enforced,
    pub sockets: bool,
}

impl Protections {
    /// What is missing, for the notice; empty when everything holds.
    fn missing(&self) -> Vec<String> {
        let mut missing = Vec::new();
        match self.files {
            assistant_sandbox::Enforced::Fully => {}
            // Kernels before Landlock ABI 4 limit files but not ports.
            assistant_sandbox::Enforced::Partly => {
                missing.push(gettext("the limit on network ports"));
            }
            assistant_sandbox::Enforced::Not => {
                missing.push(gettext("the limits on changing files and on network ports"));
            }
        }
        if !self.sockets {
            missing.push(gettext("the filter on kinds of network connection"));
        }
        missing
    }

    /// The notice to show, or none when everything holds.
    fn notice(&self) -> Option<String> {
        let missing = self.missing();
        (!missing.is_empty()).then(|| {
            // Translators: {missing} lists the protections the system
            // lacks, such as "the limit on network ports".
            gettext_f(
                "This system does not support some of the app's own protections: {missing}. The Flatpak sandbox still applies.",
                // Translators: joins two protections in the list above.
                &[("missing", &missing.join(&gettext(" and ")))],
            )
        })
    }
}

impl SimpleComponent for App {
    type Init = Protections;
    type Input = AppMsg;
    type Output = ();
    type Root = adw::ApplicationWindow;
    type Widgets = ();

    fn init_root() -> Self::Root {
        adw::ApplicationWindow::builder()
            .title(gettext("MyLongboxDB Assistant"))
            .default_width(820)
            .default_height(700)
            .build()
    }

    fn init(
        protections: Self::Init,
        window: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let unlock = UnlockPage::new();
        let setup_holder = adw::Bin::new();

        let menu = gio::Menu::new();
        menu.append(Some(&gettext("_Lock")), Some("win.lock"));
        menu.append(
            Some(&gettext("Change _Passphrase…")),
            Some("win.passphrase"),
        );
        menu.append(Some(&gettext("_Set Up Again…")), Some("win.setup"));
        menu.append(Some(&gettext("_Remove Saved Key…")), Some("win.forget"));
        menu.append(
            Some(&gettext("_Grand Comics Database…")),
            Some("win.catalogue"),
        );
        menu.append(Some(&gettext("_Value a Collection…")), Some("win.values"));
        let about = gio::Menu::new();
        about.append(Some(&gettext("Pr_eferences")), Some("win.preferences"));
        about.append(
            Some(&gettext("_About MyLongboxDB Assistant")),
            Some("win.about"),
        );
        menu.append_section(None, &about);
        let header = adw::HeaderBar::new();
        header.pack_end(
            &gtk::MenuButton::builder()
                .icon_name("open-menu-symbolic")
                .menu_model(&menu)
                .tooltip_text(gettext("Main Menu"))
                .build(),
        );
        let config = Config::load(&config::path());
        style::apply(&gtk::prelude::WidgetExt::display(&window), config.style);
        let add = AddPage::new(&header, config.batch, this_year());
        let run_header = adw::HeaderBar::new();
        run_header.pack_end(
            &gtk::MenuButton::builder()
                .icon_name("open-menu-symbolic")
                .menu_model(&menu)
                .tooltip_text(gettext("Main Menu"))
                .build(),
        );
        let run_page = RunPage::new(&run_header);
        let review = {
            let sender = sender.clone();
            ReviewPage::new(&menu_button(&menu), move |msg| {
                sender.input(AppMsg::Review(msg))
            })
        };
        let review_button = gtk::Button::builder()
            .label(gettext("_Review"))
            .use_underline(true)
            .build();
        header.pack_start(&review_button);
        let books_button = gtk::Button::builder()
            .label(gettext("_Books"))
            .use_underline(true)
            .tooltip_text(gettext("Back to looking up books"))
            .build();
        {
            let sender = sender.clone();
            books_button.connect_clicked(move |_| sender.input(AppMsg::ShowAdd));
        }
        let (values, values_problems) = Values::new(
            &menu_button(&menu),
            &books_button,
            sender.input_sender().clone(),
        );

        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .build();
        stack.add_named(&setup_holder, Some("setup"));
        stack.add_named(&unlock.root, Some("unlock"));
        stack.add_named(&add.root, Some("add"));
        stack.add_named(&run_page.root, Some("run"));
        stack.add_named(&review.root, Some("review"));
        stack.add_named(&values.root, Some("values"));
        let toasts = adw::ToastOverlay::new();
        let notice = adw::Banner::builder()
            .button_label(gettext("_Dismiss"))
            .use_markup(false)
            .build();
        if let Some(text) = protections.notice() {
            notice.set_title(&text);
            notice.set_revealed(true);
        }
        notice.connect_button_clicked(|banner| banner.set_revealed(false));
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&notice);
        content.append(&stack);
        stack.set_vexpand(true);
        toasts.set_child(Some(&content));
        window.set_content(Some(&toasts));

        // Closing during a run would lose the books not yet looked up, so
        // the update decides whether to ask first.
        let closing = Rc::new(Cell::new(false));
        {
            let (sender, closing) = (sender.clone(), closing.clone());
            window.connect_close_request(move |_| {
                if closing.get() {
                    glib::Propagation::Proceed
                } else {
                    sender.input(AppMsg::CloseRequested);
                    glib::Propagation::Stop
                }
            });
        }

        // Keys and clicks anywhere in the window count as use.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        {
            let sender = sender.clone();
            keys.connect_key_pressed(move |_, _, _, _| {
                sender.input(AppMsg::Touch);
                glib::Propagation::Proceed
            });
        }
        window.add_controller(keys);
        let clicks = gtk::GestureClick::new();
        clicks.set_propagation_phase(gtk::PropagationPhase::Capture);
        {
            let sender = sender.clone();
            clicks.connect_pressed(move |_, _, _, _| sender.input(AppMsg::Touch));
        }
        window.add_controller(clicks);
        {
            let sender = sender.clone();
            glib::timeout_add_seconds_local(30, move || {
                sender.input(AppMsg::Tick);
                glib::ControlFlow::Continue
            });
        }
        {
            let sender = sender.clone();
            unlock
                .unlock
                .connect_clicked(move |_| sender.input(AppMsg::Unlock));
        }
        {
            let sender = sender.clone();
            unlock
                .forget
                .connect_clicked(move |_| sender.input(AppMsg::Forget));
        }

        {
            let sender = sender.clone();
            add.look_up
                .connect_clicked(move |_| sender.input(AppMsg::LookUp));
        }
        {
            let sender = sender.clone();
            add.batch.connect_value_notify(move |row| {
                sender.input(AppMsg::Batch(
                    usize::try_from(row.value() as i64).unwrap_or(1),
                ));
            });
        }
        {
            let sender = sender.clone();
            run_page
                .cancel
                .connect_clicked(move |_| sender.input(AppMsg::CancelRun));
        }
        {
            let sender = sender.clone();
            run_page
                .again
                .connect_clicked(move |_| sender.input(AppMsg::LookUpMore));
        }
        {
            let sender = sender.clone();
            run_page
                .retry
                .connect_clicked(move |_| sender.input(AppMsg::TryAgain));
        }
        {
            let sender = sender.clone();
            review
                .export
                .connect_clicked(move |_| sender.input(AppMsg::Export));
        }
        for button in [&run_page.review, &review_button] {
            let sender = sender.clone();
            button.connect_clicked(move |_| sender.input(AppMsg::ShowReview));
        }
        {
            let sender = sender.clone();
            review
                .add_books
                .connect_clicked(move |_| sender.input(AppMsg::ShowAdd));
        }
        // Results that cannot be read are set aside rather than lost, and
        // rather than overwritten by the next save.
        let (results, unreadable) = match results::load(&results_path(), this_year()) {
            // Copies of one issue share its facts, however they were
            // left.
            Ok(mut results) => {
                copies::share(&mut results, this_year());
                (results, None)
            }
            Err(why) => {
                let _ = std::fs::rename(
                    results_path(),
                    results_path().with_extension("unreadable.json"),
                );
                (Vec::new(), Some(why))
            }
        };
        review_button.set_visible(!results.is_empty());
        let (catalog, catalog_problem) = match catalogue::open() {
            Ok(catalog) => (catalog.map(Arc::new), None),
            Err(why) => (None, Some(why)),
        };
        let model = Self {
            session: Session::locked(config::key_file().exists(), Instant::now()),
            config,
            client: Client::new(),
            window,
            stack,
            setup_holder,
            unlock,
            add,
            run_page,
            run: None,
            review,
            review_button,
            values,
            results,
            view: View::Add,
            pending: Vec::new(),
            replacing: None,
            catalog,
            importing: None,
            toasts,
            told_waiting: Cell::new(false),
            closing,
            sender,
        };
        model.action("lock", || AppMsg::Lock);
        model.action("passphrase", || AppMsg::ChangePassphrase);
        model.action("setup", || AppMsg::SetUpAgain);
        model.action("forget", || AppMsg::Forget);
        model.action("catalogue", || AppMsg::Catalogue);
        model.action("about", || AppMsg::ShowAbout);
        model.action("preferences", || AppMsg::Preferences);
        model.action("values", || AppMsg::ShowValues);
        model.show_start();
        model.review.show_list(&model.results);
        if let Some(why) = unreadable {
            model.toast(&gettext_f(
                "The saved looked-up books could not be read and were set aside: {why}",
                &[("why", &why)],
            ));
        }
        if let Some(why) = catalog_problem {
            model.toast(&why);
        }
        for why in values_problems {
            model.toast(&why);
        }
        ComponentParts { model, widgets: () }
    }

    fn update(&mut self, msg: AppMsg, sender: ComponentSender<Self>) {
        match msg {
            AppMsg::SetupDone(done) => {
                let SetupDone {
                    provider,
                    model,
                    key,
                    passphrase,
                } = *done;
                // A key for the other provider, already unlocked, is kept.
                let mut keys = self.session.keys().cloned().unwrap_or_default();
                match provider {
                    ProviderChoice::Anthropic => keys.anthropic = Some(key),
                    ProviderChoice::OpenRouter => keys.openrouter = Some(key),
                }
                let config = Config {
                    provider: Some(provider),
                    model,
                    batch: self.config.batch,
                    style: self.config.style,
                };
                match passphrase {
                    Some(passphrase) => {
                        let sender = sender.clone();
                        Self::seal_and_save(keys, passphrase, move |saved| {
                            sender.input(AppMsg::Saved(saved, config));
                        });
                    }
                    None => {
                        // Not saving means no earlier key file stays
                        // behind either.
                        let _ = std::fs::remove_file(config::key_file());
                        sender.input(AppMsg::Saved(Ok(keys), config));
                    }
                }
            }
            AppMsg::Saved(Ok(keys), config) => {
                if let Err(e) = config.save(&config::path()) {
                    self.toast(&gettext_f(
                        "Your choices could not be saved: {why}",
                        &[("why", e.message())],
                    ));
                }
                self.config = config;
                let saved = config::key_file().exists();
                self.session.unlock(keys, saved, Instant::now());
                self.show_work();
            }
            AppMsg::Saved(Err(e), _) => {
                self.toast(&gettext_f(
                    "The key could not be saved: {why}",
                    &[("why", &error_text(&e))],
                ));
            }
            AppMsg::Unlock => {
                let Some(passphrase) = self.unlock.take() else {
                    return;
                };
                self.unlock.show_problem(None);
                self.unlock.busy(true);
                let sender = sender.clone();
                open_key_file(config::key_file(), passphrase, move |opened| {
                    sender.input(AppMsg::Unlocked(opened));
                });
            }
            AppMsg::Unlocked(Ok(keys)) => {
                self.session.unlock(keys, true, Instant::now());
                if self
                    .config
                    .provider
                    .is_some_and(|p| self.session.key(p).is_some())
                {
                    self.show_work();
                } else {
                    self.show_setup();
                }
            }
            AppMsg::Unlocked(Err(e)) => {
                self.unlock.busy(false);
                self.unlock.show_problem(Some(&error_text(&e)));
                self.unlock.entry.grab_focus();
            }
            AppMsg::CloseRequested => match self.run.as_ref().map_or(0, Run::lost_if_closed) {
                0 if self.values.busy() => self.confirm_close_valuing(),
                0 => self.close_now(),
                lost => self.confirm_close(lost),
            },
            AppMsg::CloseConfirmed => {
                if let Some(run) = &self.run {
                    run.cancel();
                }
                self.values.cancel();
                self.close_now();
            }
            AppMsg::Lock => {
                self.session.lock();
                self.show_start();
            }
            AppMsg::Touch => self.session.touch(Instant::now()),
            AppMsg::Tick => {
                if self.session.lock_if_idle(Instant::now()) {
                    self.show_start();
                    self.toast(&gettext("Locked after a quarter of an hour unused."));
                }
            }
            AppMsg::SetUpAgain => self.show_setup(),
            AppMsg::ChangePassphrase => {
                if self.session.is_unlocked() {
                    self.ask_new_passphrase();
                } else {
                    self.toast(&gettext("Unlock first, then change the passphrase."));
                }
            }
            AppMsg::NewPassphrase(passphrase) => {
                let Some(keys) = self.session.keys().cloned() else {
                    return;
                };
                let sender = sender.clone();
                Self::seal_and_save(keys, passphrase, move |saved| {
                    sender.input(AppMsg::PassphraseSaved(saved.map(|_| ())));
                });
            }
            AppMsg::PassphraseSaved(Ok(())) => {
                if let Some(keys) = self.session.keys().cloned() {
                    self.session.unlock(keys, true, Instant::now());
                }
                self.toast(&gettext("The passphrase is changed."));
            }
            AppMsg::PassphraseSaved(Err(e)) => self.toast(&error_text(&e)),
            AppMsg::Forget => self.confirm_forget(),
            AppMsg::Batch(batch) => {
                self.config.batch = batch;
                let _ = self.config.save(&config::path());
            }
            AppMsg::LookUp => {
                if !self.add.ready() {
                    return;
                }
                let (lines, _) = self.add.parsed(this_year());
                let mut books: Vec<Book> = lines.into_iter().map(Book::line).collect();
                books.extend(self.add.photo_books().into_iter().map(|b| {
                    let mut sizes = vec![b.front.size];
                    sizes.extend(b.back.as_ref().map(|p| p.size));
                    Book::photos(
                        b.label(),
                        Photo::new(b.front.jpeg.clone()),
                        b.back.as_ref().map(|p| Photo::new(p.jpeg.clone())),
                        sizes,
                        None,
                    )
                }));
                if books.len() > self.config.batch {
                    return;
                }
                self.pending = books;
                self.replacing = None;
                self.ask_to_run();
            }
            AppMsg::Estimated(estimate) => self.confirm_run(estimate),
            AppMsg::Confirmed(Some(passphrase)) => {
                let sender = sender.clone();
                open_key_file(config::key_file(), passphrase, move |opened| {
                    sender.input(AppMsg::RunKeys(opened));
                });
            }
            AppMsg::Confirmed(None) => {
                if let Some(keys) = self.session.keys().cloned() {
                    self.start_run(&keys);
                }
            }
            AppMsg::RunKeys(Ok(keys)) => {
                self.session.unlock(keys.clone(), true, Instant::now());
                self.start_run(&keys);
            }
            AppMsg::RunKeys(Err(e)) => {
                self.toast(&error_text(&e));
            }
            AppMsg::RunEvent(event) => {
                let Some(run) = &mut self.run else {
                    return;
                };
                let found = run.apply(event);
                let replaces = run.replaces;
                self.run_page.show(run);
                // Each looked-up book is kept as soon as it is done; a
                // picked candidate's takes its unsettled entry's place.
                if let Some(book) = found {
                    match replaces.filter(|i| *i < self.results.len()) {
                        Some(i) => self.results[i] = book,
                        None => self.results.push(book),
                    }
                    copies::share(&mut self.results, this_year());
                    self.save_results();
                }
            }
            AppMsg::RunDone(summary) => {
                if let Some(run) = &mut self.run {
                    run.finish(&summary);
                    self.run_page.show(run);
                }
            }
            AppMsg::CancelRun => {
                if let Some(run) = &self.run {
                    run.cancel();
                    self.run_page.show(run);
                }
            }
            AppMsg::LookUpMore => {
                if self.run.as_ref().is_some_and(|r| r.finished) {
                    self.run = None;
                    self.add.clear();
                    self.view = View::Add;
                    self.show_work();
                }
            }
            AppMsg::ShowReview => {
                // The notice of books kept from before can still be
                // showing after the app locks.
                if !self.session.is_unlocked() {
                    return;
                }
                if self.run.as_ref().is_some_and(|r| r.finished) {
                    self.run = None;
                    self.add.clear();
                }
                self.view = View::Review;
                self.review.close_book();
                self.show_work();
            }
            AppMsg::ShowValues => {
                if !self.session.is_unlocked() {
                    return;
                }
                self.view = View::Values;
                self.show_work();
            }
            AppMsg::Values(msg) => {
                let mut ctx = Ctx {
                    window: &self.window,
                    toasts: &self.toasts,
                    client: &self.client,
                    config: &self.config,
                    session: &mut self.session,
                };
                self.values.update(msg, &mut ctx);
            }
            AppMsg::ShowAdd => {
                self.view = if self.run.is_some() {
                    View::Run
                } else {
                    View::Add
                };
                self.show_work();
            }
            AppMsg::Review(msg) => self.review_msg(msg),
            AppMsg::Edited(i, key, text) => {
                if i >= self.results.len() {
                    return;
                }
                // A cover date is shown and typed as Apr 1990, and kept as
                // MyLongboxDB imports it.
                let kept = match (key, crate::format::parse_cover_date(&text)) {
                    ("cover_date", Ok(date)) => Ok(date.map(|d| d.to_string()).unwrap_or_default()),
                    ("cover_date", Err(())) => Err(gettext_f(
                        "“{text}” is not a cover date, such as Apr 1990",
                        &[("text", text.trim())],
                    )),
                    _ => Ok(text.clone()),
                };
                // An edit to a copy's issue facts changes them in every
                // copy.
                let edited = kept.and_then(|kept| {
                    copies::change(&mut self.results, i, this_year(), |d| {
                        d.set_value(key, &kept, this_year())
                    })
                    .unwrap_or(Ok(()))
                });
                match edited {
                    Ok(()) => {
                        self.save_results();
                        self.refresh_open_book(i);
                    }
                    Err(why) => {
                        self.toast(&why);
                        // Asked again with what was typed, to correct it.
                        self.edit_value(i, key, Some(&text));
                    }
                }
            }
            AppMsg::TryAgain => {
                let others = self
                    .run
                    .as_ref()
                    .filter(|r| r.finished)
                    .map(Run::unfinished)
                    .unwrap_or_default();
                if !others.is_empty() {
                    self.pending = others;
                    self.replacing = None;
                    self.ask_to_run();
                }
            }
            AppMsg::Export => self.export(),
            AppMsg::Exported(Err(why), ..) => self.tell(
                &gettext("Could Not Export"),
                &gettext_f(
                    "Nothing was exported, and the books are still here: {why}",
                    &[("why", &why)],
                ),
            ),
            AppMsg::Exported(Ok(()), drafts, unticked) => {
                // Exported books are no longer kept; matched by content,
                // since the list may have changed while the file was saved.
                self.results
                    .retain(|b| !(b.included && drafts.contains(&b.draft)));
                self.save_results();
                self.review.close_book();
                if self.results.is_empty() {
                    self.view = View::Add;
                }
                self.show_work();
                let exported = if drafts.len() == 1 {
                    gettext("1 book was exported.")
                } else {
                    gettext_f(
                        "{count} books were exported.",
                        &[("count", &drafts.len().to_string())],
                    )
                };
                let mut body = gettext_f(
                    "{exported} In MyLongboxDB, choose Import Books and pick the file; \
                     it shows what will be added before anything is.",
                    &[("exported", &exported)],
                );
                if unticked > 0 {
                    body.push_str("\n\n");
                    body.push_str(&gettext_f(
                        "{unticked} values you did not tick were left out.",
                        &[("unticked", &unticked.to_string())],
                    ));
                }
                self.tell(&gettext("Export Saved"), &body);
            }
            AppMsg::DiscardConfirmed(i) => {
                if i < self.results.len() {
                    self.results.remove(i);
                    self.review.close_book();
                    self.save_results();
                    if self.results.is_empty() {
                        self.view = View::Add;
                        self.show_work();
                    }
                }
            }
            AppMsg::Forgotten => {
                let _ = std::fs::remove_file(config::key_file());
                self.session = Session::locked(false, Instant::now());
                self.show_setup();
            }
            AppMsg::Catalogue => self.show_catalogue(),
            AppMsg::ShowAbout => {
                crate::about::show(&self.window, self.catalog.as_ref().map(|c| c.about()));
            }
            AppMsg::Preferences => {
                let sender = sender.clone();
                style::preferences(&self.window, self.config.style, move |style| {
                    sender.input(AppMsg::Style(style));
                });
            }
            AppMsg::Style(style) => {
                self.config.style = style;
                let _ = self.config.save(&config::path());
                style::apply(&gtk::prelude::WidgetExt::display(&self.window), style);
            }
            AppMsg::CatalogueFile(file) => self.add_catalogue(&file),
            AppMsg::CatalogueProgress(step, count) => {
                if let Some(progress) = &mut self.importing {
                    progress.show(step, count);
                }
            }
            AppMsg::CatalogueAdded(result) => {
                if let Some(progress) = self.importing.take() {
                    progress.close();
                }
                match result {
                    Ok(_) => match catalogue::open() {
                        Ok(Some(catalog)) => {
                            let about = catalog.about();
                            self.catalog = Some(Arc::new(catalog));
                            self.tell(
                                &gettext("Grand Comics Database Added"),
                                &gettext_f(
                                    "{copy} Lookups check it before searching the web.",
                                    &[("copy", &catalogue::described(&about))],
                                ),
                            );
                        }
                        Ok(None) => {}
                        Err(why) => self.toast(&why),
                    },
                    Err(assistant_gcd::ImportError::Cancelled) => {
                        self.toast(&catalogue::failed(&assistant_gcd::ImportError::Cancelled));
                    }
                    Err(e) => self.tell(
                        &gettext("Could Not Add the Grand Comics Database"),
                        &catalogue::failed(&e),
                    ),
                }
            }
            AppMsg::RemoveCatalogue => {
                self.catalog = None;
                match catalogue::remove() {
                    Ok(()) => self.toast(&gettext(
                        "Your copy of the Grand Comics Database is removed.",
                    )),
                    Err(e) => self.toast(&gettext_f(
                        "Your copy of the Grand Comics Database could not be removed: {why}",
                        &[("why", &e.to_string())],
                    )),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use assistant_sandbox::Enforced;

    #[test]
    fn the_owner_is_told_only_what_the_system_lacks() {
        let all = Protections {
            files: Enforced::Fully,
            sockets: true,
        };
        assert_eq!(all.notice(), None);
        let no_ports = Protections {
            files: Enforced::Partly,
            sockets: true,
        };
        let text = no_ports.notice().unwrap();
        assert!(text.contains("the limit on network ports."), "{text}");
        assert!(text.contains("Flatpak sandbox still applies"));
        let neither = Protections {
            files: Enforced::Not,
            sockets: false,
        };
        let text = neither.notice().unwrap();
        assert!(
            text.contains("changing files and on network ports and the filter"),
            "{text}"
        );
    }
}
