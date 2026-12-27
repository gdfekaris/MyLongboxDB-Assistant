//! A run against a scripted provider. Every book and answer is made up.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use serde_json::json;

use super::*;
use crate::cost::{Usage, anthropic_price};
use crate::date::Date;
use crate::lookup::{
    Failure, Provider, Reply, Research, ResearchRequest, SchemaRequest, Source, Spent,
};
use crate::model::Verification;
use crate::money::Picodollars;

pub(super) const PAGE: &str = "https://www.pricecharting.com/game/comic-books-astonishing-robot-tales/astonishing-robot-tales-12-1994";
const CENT: i64 = 10_000_000_000;

pub(super) fn id(n: u32) -> String {
    format!("0b7c2a52-3a0e-4f0e-9d1c-6f5a3d2b{n:04}")
}

/// A collection of `issues` common books, one copy each, with a second
/// copy of the first issue in another grade, signed.
fn copies(issues: u32) -> Vec<OwnedCopy> {
    let mut csv = String::from(
        "Copy ID,Series,Issue Number,Cover Date,Grade,Grade Type,Category,Signatures\r\n",
    );
    for n in 1..=issues {
        csv.push_str(&format!(
            "{},Astonishing Robot Tales,{n},1994-06,9.2,raw,comic,\r\n",
            id(n)
        ));
    }
    csv.push_str(&format!(
        "{},Astonishing Robot Tales,1,1994-06,6.0,raw,comic,Ada Penn | coa\r\n",
        id(900)
    ));
    let collection = read_csv(csv.as_bytes()).unwrap();
    assert_eq!(collection.notes, []);
    collection.copies
}

pub(super) fn today() -> Date {
    Date::new(2026, 12, 27).unwrap()
}

fn new_run(issues: u32) -> ValueRun {
    ValueRun::new(&copies(issues), &Scope::default(), today())
}

fn spent(cents: i64) -> Spent {
    Spent::of(
        Usage {
            input_tokens: 1000,
            output_tokens: 100,
            ..Usage::default()
        },
        Some(Picodollars(cents * CENT)),
    )
}

/// Answers every lookup the same way, unless `research` says otherwise
/// for one, and keeps what each research was told.
type Fails = dyn Fn(usize, &ResearchRequest) -> Option<Failure> + Sync;

pub(super) struct Scripted {
    research: Box<Fails>,
    /// A question every lookup asks, unless told the owner's answer.
    pub(super) question: &'static str,
    pub(super) asked: Mutex<Vec<String>>,
    count: AtomicUsize,
}

impl Scripted {
    pub(super) fn new(
        research: impl Fn(usize, &ResearchRequest) -> Option<Failure> + Sync + 'static,
    ) -> Self {
        Self {
            research: Box::new(research),
            question: "",
            asked: Mutex::new(Vec::new()),
            count: AtomicUsize::new(0),
        }
    }

    pub(super) fn sound() -> Self {
        Self::new(|_, _| None)
    }
}

impl Provider for Scripted {
    fn research(&self, request: &ResearchRequest, _: &AtomicBool) -> Reply<Research> {
        let n = self.count.fetch_add(1, Ordering::SeqCst);
        self.asked.lock().unwrap().push(request.user.clone());
        let answer = match (self.research)(n, request) {
            Some(failure) => Err(failure),
            None => Ok(Research {
                text: "Three raw sales, $3 to $5 [1].".into(),
                sources: vec![Source {
                    url: PAGE.into(),
                    title: "Astonishing Robot Tales prices".into(),
                    cited_text: "2026-12-01 Astonishing Robot Tales $4.00".into(),
                }],
            }),
        };
        Reply {
            answer,
            spent: spent(30),
        }
    }

    fn answer(&self, request: &SchemaRequest, _: &AtomicBool) -> Reply<String> {
        let question = if request.user.contains("The owner answers:") {
            ""
        } else {
            self.question
        };
        let answer = if request.name == "value" {
            json!({
                "status": "priced", "edition": "Astonishing Robot Tales, raw", "sources": [1],
                "newest_sale": "2026-12", "basis": "sold_ungraded", "low": "3", "high": "5",
                "confidence": "medium", "note": "Three raw sales.", "question": question,
                "signed_sales": "", "difference": "",
            })
        } else {
            json!({"verdict": "supported", "problem": ""})
        };
        Reply {
            answer: Ok(answer.to_string()),
            spent: spent(5),
        }
    }
}

pub(super) struct Sat {
    pub(super) summary: ValueSummary,
    saves: usize,
    events: Vec<ValueEvent>,
}

pub(super) fn sit(
    provider: &Scripted,
    run: &Mutex<ValueRun>,
    options: &ValueOptions,
    cancel_after: Option<usize>,
) -> Sat {
    let cancel = AtomicBool::new(false);
    let saves = AtomicUsize::new(0);
    let events = Mutex::new(Vec::new());
    let summary = run_values(
        provider,
        run,
        options,
        &cancel,
        &|_| {
            let saved = saves.fetch_add(1, Ordering::SeqCst) + 1;
            if cancel_after.is_some_and(|after| saved >= after) {
                cancel.store(true, Ordering::SeqCst);
            }
            Ok(())
        },
        &|event| events.lock().unwrap().push(event),
    );
    Sat {
        summary,
        saves: saves.into_inner(),
        events: events.into_inner().unwrap(),
    }
}

pub(super) fn one_at_a_time() -> ValueOptions {
    ValueOptions {
        workers: 1,
        ..ValueOptions::new(today())
    }
}

#[test]
fn a_run_holds_one_lookup_for_each_edition_and_grade() {
    let run = new_run(3);
    assert_eq!(run.groups.len(), 4);
    assert_eq!(
        run.counts(),
        Counts {
            pending: 4,
            ..Counts::default()
        }
    );
    let signed = &run.groups[3];
    assert_eq!(signed.copies[0].copy_id.to_string(), id(900));
    assert_eq!(signed.copies[0].signatures[0].name, "Ada Penn");
    assert_eq!(
        signed.copies[0].signatures[0].verification,
        Verification::Coa
    );
    // A signed copy is worth the most looking.
    assert_eq!(signed.tier, Tier::A);

    let one_series = ValueRun::new(
        &copies(3),
        &Scope {
            series: Some("Some Other Series".into()),
            ..Scope::default()
        },
        today(),
    );
    assert!(one_series.groups.is_empty());
}

#[test]
fn a_run_prices_every_lookup_and_is_saved_after_each() {
    let run = Mutex::new(new_run(3));
    let provider = Scripted::sound();
    let sat = sit(&provider, &run, &ValueOptions::new(today()), None);
    assert_eq!(sat.summary.stopped, Stopped::Done);
    assert_eq!(sat.summary.priced, 4);
    assert_eq!(sat.saves, 4);
    assert_eq!(sat.summary.spent.cost, Picodollars(4 * 40 * CENT));
    let run = run.into_inner().unwrap();
    assert_eq!(run.cost, Picodollars(4 * 40 * CENT));
    assert!(run.cost_known);
    assert_eq!(run.counts().priced, 4);
    for group in &run.groups {
        assert_eq!(group.priced_on, Some(today()));
        let State::Priced(value) = &group.state else {
            panic!("not priced");
        };
        assert_eq!((value.low_cents, value.high_cents), (300, 500));
        assert!(value.accepted);
    }
    let started = sat
        .events
        .iter()
        .filter(|e| matches!(e, ValueEvent::Started(_)))
        .count();
    assert_eq!((started, sat.events.len()), (4, 8));
    // No request names a copy or who signed it.
    for asked in provider.asked.lock().unwrap().iter() {
        assert!(
            !asked.contains("0b7c2a52") && !asked.contains("Ada Penn"),
            "{asked}"
        );
    }
}

#[test]
fn a_stopped_run_goes_on_from_where_it_was() {
    let run = Mutex::new(new_run(3));
    let provider = Scripted::sound();
    let first = sit(&provider, &run, &one_at_a_time(), Some(2));
    assert_eq!(first.summary.stopped, Stopped::Cancelled);
    assert_eq!(first.summary.priced, 2);
    assert_eq!(run.lock().unwrap().counts().pending, 2);

    // As after the app was closed: the run is read back from its text.
    let kept = ValueRun::from_json(&run.lock().unwrap().to_json()).unwrap();
    assert_eq!(kept, *run.lock().unwrap());
    let run = Mutex::new(kept);
    let second = sit(&provider, &run, &one_at_a_time(), None);
    assert_eq!(second.summary.stopped, Stopped::Done);
    assert_eq!(second.summary.priced, 2);
    assert_eq!(provider.count.load(Ordering::SeqCst), 4);
    let run = run.into_inner().unwrap();
    assert_eq!(run.counts().priced, 4);
    assert_eq!(run.cost, Picodollars(4 * 40 * CENT));

    // With nothing left, a sitting makes no request.
    let run = Mutex::new(run);
    let third = sit(&provider, &run, &one_at_a_time(), None);
    assert_eq!((third.summary.stopped, third.saves), (Stopped::Done, 0));
    assert_eq!(provider.count.load(Ordering::SeqCst), 4);
}

#[test]
fn a_later_lookup_of_an_edition_starts_from_its_page_of_sales() {
    let run = Mutex::new(new_run(2));
    let provider = Scripted::sound();
    sit(&provider, &run, &one_at_a_time(), None);
    let asked = provider.asked.lock().unwrap();
    // The third lookup is the first issue again, in another grade.
    assert!(!asked[0].contains("page of sales"));
    assert!(!asked[1].contains("page of sales"));
    assert!(asked[2].contains(&format!("The issue's page of sales may be {PAGE}\n")));
}

#[test]
fn a_sitting_stops_before_it_could_pass_its_cost_limit() {
    let price = anthropic_price("claude-opus-5-5").unwrap();
    let run = Mutex::new(new_run(5));
    let most = estimate_value(
        &price,
        &ValueSettings::of(Tier::C, &run.lock().unwrap().groups[0].facts, today()),
    )
    .most;
    // Room for the worst case of one lookup beside what two have cost.
    let limit = Picodollars(most.0 + 2 * 40 * CENT);
    let options = ValueOptions {
        cost_limit: Some((limit, price)),
        ..one_at_a_time()
    };
    let provider = Scripted::sound();
    let sat = sit(&provider, &run, &options, None);
    assert_eq!(sat.summary.stopped, Stopped::CostLimit);
    assert_eq!(sat.summary.priced, 3);
    assert!(sat.summary.spent.cost <= limit);
    assert_eq!(run.lock().unwrap().counts().pending, 3);
}

#[test]
fn a_refused_key_stops_the_sitting_at_once() {
    let run = Mutex::new(new_run(5));
    let provider = Scripted::new(|n, _| (n == 1).then(|| Failure::Refused("no credit".into())));
    let sat = sit(&provider, &run, &one_at_a_time(), None);
    assert!(matches!(sat.summary.stopped, Stopped::Refused(_)));
    assert_eq!((sat.summary.priced, sat.summary.failed), (1, 1));
    let mut run = run.into_inner().unwrap();
    assert_eq!(
        run.counts(),
        Counts {
            pending: 4,
            priced: 1,
            failed: 1,
            not_priced: 0
        }
    );
    // The failed lookup's cost is still counted, and it can be asked for
    // again.
    assert_eq!(run.cost, Picodollars((40 + 30) * CENT));
    run.retry_failed();
    assert_eq!(run.counts().pending, 5);
}

#[test]
fn lookups_failing_one_after_another_stop_the_sitting() {
    let run = Mutex::new(new_run(9));
    let provider = Scripted::new(|n, _| (n >= 2).then_some(Failure::Declined(None)));
    let sat = sit(&provider, &run, &one_at_a_time(), None);
    assert!(matches!(sat.summary.stopped, Stopped::Failing(_)));
    assert_eq!((sat.summary.priced, sat.summary.failed), (2, 5));
    assert_eq!(run.lock().unwrap().counts().pending, 3);

    // A failure now and then does not.
    let run = Mutex::new(new_run(9));
    let provider = Scripted::new(|n, _| (n % 2 == 0).then_some(Failure::Cut));
    let sat = sit(&provider, &run, &one_at_a_time(), None);
    assert_eq!(sat.summary.stopped, Stopped::Done);
    assert_eq!((sat.summary.priced, sat.summary.failed), (5, 5));
}

#[test]
fn a_lookup_cut_short_by_the_owner_is_still_to_do() {
    let run = Mutex::new(new_run(3));
    let provider = Scripted::new(|n, _| (n == 1).then_some(Failure::Cancelled));
    let sat = sit(&provider, &run, &one_at_a_time(), None);
    assert_eq!(sat.summary.stopped, Stopped::Cancelled);
    assert_eq!((sat.summary.priced, sat.summary.failed), (1, 0));
    assert_eq!(
        run.lock().unwrap().counts(),
        Counts {
            pending: 3,
            priced: 1,
            ..Counts::default()
        }
    );
}

#[test]
fn a_run_that_cannot_be_written_spends_no_more() {
    let run = Mutex::new(new_run(5));
    let provider = Scripted::sound();
    let summary = run_values(
        &provider,
        &run,
        &one_at_a_time(),
        &AtomicBool::new(false),
        &|_| Err(std::io::Error::other("the disk is full")),
        &|_| {},
    );
    assert_eq!(
        summary.stopped,
        Stopped::NotSaved("the disk is full".into())
    );
    assert_eq!(provider.count.load(Ordering::SeqCst), 1);
}

#[test]
fn two_lookups_at_once_never_take_the_same_one() {
    let run = Mutex::new(new_run(40));
    let provider = Scripted::sound();
    let sat = sit(&provider, &run, &ValueOptions::new(today()), None);
    assert_eq!(sat.summary.priced, 41);
    assert_eq!(provider.count.load(Ordering::SeqCst), 41);
    let mut started: Vec<usize> = sat
        .events
        .iter()
        .filter_map(|e| match e {
            ValueEvent::Started(index) => Some(*index),
            ValueEvent::Finished { .. } => None,
        })
        .collect();
    started.sort_unstable();
    assert_eq!(started, (0..41).collect::<Vec<_>>());
}

#[test]
fn a_run_is_kept_in_a_private_file_and_read_back() {
    let dir = std::env::temp_dir().join(format!("assistant-run-test-{}", std::process::id()));
    let path = dir.join("values-run.json");
    assert_eq!(ValueRun::load(&path), Ok(None));
    let run = Mutex::new(new_run(2));
    let provider = Scripted::new(|n, _| (n == 1).then_some(Failure::Cut));
    sit(&provider, &run, &one_at_a_time(), None);
    let run = run.into_inner().unwrap();
    run.save(&path).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert_eq!(ValueRun::load(&path), Ok(Some(run)));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn an_altered_run_file_cannot_slip_in_what_no_lookup_would_pass() {
    let run = Mutex::new(new_run(1));
    sit(&Scripted::sound(), &run, &one_at_a_time(), None);
    let text = run.into_inner().unwrap().to_json();
    assert!(ValueRun::from_json(&text).is_ok());
    let altered = |from: &str, to: &str| {
        assert!(text.contains(from), "{from}");
        ValueRun::from_json(&text.replacen(from, to, 1))
    };
    for (from, to) in [
        ("\"version\":1", "\"version\":2"),
        ("\"low_cents\":300", "\"low_cents\":900"),
        ("\"high_cents\":500", "\"high_cents\":100000000000"),
        ("\"basis\":\"sold_ungraded\"", "\"basis\":\"guide\""),
        ("\"basis\":\"sold_ungraded\"", "\"basis\":\"asking\""),
        ("\"confidence\":\"medium\"", "\"confidence\":\"low\""),
        ("\"used\":[0]", "\"used\":[3]"),
        ("\"used\":[0]", "\"used\":[]"),
        ("\"question\":\"\"", "\"question\":\"Which cover?\""),
        (
            &format!("\"page\":\"{PAGE}\""),
            "\"page\":\"https://example.org/other\"",
        ),
        ("\"state\":\"priced\"", "\"state\":\"pending\""),
        ("\"tier\":\"c\"", "\"tier\":\"z\""),
        ("\"grade_type\":\"raw\"", "\"grade_type\":\"sealed\""),
        ("\"verification\":\"coa\"", "\"verification\":\"trust me\""),
        ("\"priced_on\":\"2026-12-27\"", "\"priced_on\":null"),
        ("\"cost_known\":true", "\"cost_known\":true,\"run\":\"rm\""),
        (&id(900), &id(1)),
    ] {
        assert!(altered(from, to).is_err(), "{from} -> {to}");
    }
}

#[test]
fn an_answered_question_is_told_to_the_next_lookup_and_kept() {
    let run = Mutex::new(new_run(1));
    let provider = Scripted {
        question: "Which of the two covers is it?",
        ..Scripted::sound()
    };
    sit(&provider, &run, &one_at_a_time(), None);
    let mut kept = run.into_inner().unwrap();
    let State::Priced(value) = &kept.groups[0].state else {
        panic!("the first lookup was priced");
    };
    assert!(!value.accepted && !value.question.is_empty());
    // An answer needs words, and a question to answer.
    assert!(!kept.answer(0, "  "));
    assert!(!kept.answer(7, "The rocket cover"));
    kept.include(0, true);
    assert!(kept.answer(0, " The rocket\ncover "));
    assert_eq!(kept.groups[0].state, State::Pending);
    assert_eq!(kept.groups[0].review.include, None);
    assert_eq!(kept.counts().pending, 1);
    let kept = ValueRun::from_json(&kept.to_json()).unwrap();
    let run = Mutex::new(kept);
    provider.asked.lock().unwrap().clear();
    sit(&provider, &run, &one_at_a_time(), None);
    let asked = provider.asked.lock().unwrap();
    assert_eq!(asked.len(), 1);
    assert!(
        asked[0].contains(
            "An earlier lookup of this copy asked the owner: Which of the two covers is it?\n\
             The owner answers: The rocket cover\n"
        ),
        "{}",
        asked[0]
    );
    let run = run.into_inner().unwrap();
    let State::Priced(value) = &run.groups[0].state else {
        panic!("the second lookup was priced");
    };
    assert!(value.accepted && value.question.is_empty());
    assert_eq!(
        run.groups[0].review.answered,
        Some((
            "Which of the two covers is it?".to_owned(),
            "The rocket cover".to_owned()
        ))
    );
    // The answer is all of the owner's words a request carries: no
    // other lookup is told it.
    assert!(!asked[0].contains(&id(1)));
}

#[test]
fn an_altered_run_file_cannot_slip_in_a_range_or_an_answer_that_cannot_be() {
    let mut run = new_run(1);
    assert!(run.set_range(0, Some((400, 900)), today()));
    assert!(!run.set_range(0, Some((900, 400)), today()));
    assert!(!run.set_range(0, Some((-1, 400)), today()));
    assert!(!run.set_range(0, Some((0, 100_000_000_100)), today()));
    run.groups[0].review.answered = Some(("Which cover?".into(), "The rocket cover".into()));
    let text = run.to_json();
    assert_eq!(ValueRun::from_json(&text), Ok(run));
    for (from, to) in [
        ("\"low_cents\":400", "\"low_cents\":901"),
        ("\"set_on\":\"2026-12-27\"", "\"set_on\":\"soon\""),
        ("\"answer\":\"The rocket cover\"", "\"answer\":\"\""),
        ("\"question\":\"Which cover?\"", "\"question\":\" \""),
    ] {
        assert!(text.contains(from), "{from}");
        assert!(
            ValueRun::from_json(&text.replacen(from, to, 1)).is_err(),
            "{from} -> {to}"
        );
    }
}
