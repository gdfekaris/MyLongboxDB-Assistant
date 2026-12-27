//! Valuing a collection over hours and more than one sitting: the
//! lookups a run needs, what each came to, and what it has cost, kept
//! in one file that is written after every lookup, so a run that is
//! stopped, or that the machine stops, goes on from where it was.
//!
//! The file stays on the machine. It names copies by their ids and
//! holds who signed them, which no request carries, so that a finished
//! run can write the values file without the export being opened again.

use std::collections::HashSet;
use std::io::Read;
use std::path::Path;
use std::str::FromStr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::cost::Price;
use crate::date::{Date, PartialDate};
use crate::lookup::{Failure, LookupError, Provider, Source, Spent, clean};
use crate::model::{Binding, Category, Confidence, Distribution, Grade, GradeType, Verification};
use crate::money::Picodollars;
use crate::results::write_private;

use super::collection::{BOOK_CONDITIONS, OwnedCopy, PAGE_QUALITIES, Signature, cover_date};
use super::file::Basis;
use super::lookup::{
    MAX_ANSWER, Subject, Valuation, ValueSettings, Valued, estimate_value, price_page, value_copy,
};
use super::plan::{Facts, Scope, Tier, groups};

/// The format written; a file of another one is not read.
const VERSION: u32 = 1;
/// A run file larger than this is not read.
const MAX_FILE_BYTES: u64 = 200 * 1024 * 1024;
/// The most lookups a run may hold.
const MAX_GROUPS: usize = 100_000;
/// Lookups made at once unless set otherwise, and the most allowed: the
/// site the sales are read from turns away bursts of readers.
pub const DEFAULT_WORKERS: usize = 2;
const MAX_WORKERS: usize = 2;
/// A run stops after this many lookups in a row have failed, as the
/// next would most likely fail the same way and still be paid for.
const MAX_FAILURES_IN_A_ROW: usize = 5;
/// No book is taken to be worth more than this, in cents.
const MAX_CENTS: i64 = 10_000_000 * 100;

/// One copy a lookup answers for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunCopy {
    pub copy_id: Uuid,
    /// The copy's line in the export's `collection.csv`.
    pub line: u64,
    pub signatures: Vec<Signature>,
    /// The copy's edition only exists signed, so its price is already
    /// that of a signed book and no premium is added.
    pub signed_as_sold: bool,
}

/// A range of the owner's own, in cents, and the day they set it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnRange {
    pub low_cents: i64,
    pub high_cents: i64,
    pub set_on: Date,
}

/// What the owner decided about one lookup on reviewing it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Review {
    /// Whether its value goes into the values file; `None` leaves that
    /// as the lookup did.
    pub include: Option<bool>,
    /// A range in place of the lookup's.
    pub range: Option<OwnRange>,
    /// A question a lookup asked and the owner's answer, which the next
    /// lookup of the copy is told.
    pub answered: Option<(String, String)>,
}

/// How far one lookup has come.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Pending,
    Priced(Box<Valuation>),
    /// The research gave no range, and why.
    NotPriced {
        why: String,
        research: String,
    },
    /// The lookup failed, and why. It is tried again only when asked.
    Failed(String),
}

/// One lookup of a run and the copies it answers for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunGroup {
    pub facts: Facts,
    pub tier: Tier,
    pub copies: Vec<RunCopy>,
    pub state: State,
    /// The day it was priced, which its value is dated.
    pub priced_on: Option<Date>,
    pub review: Review,
}

/// How many of a run's lookups are in each state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub pending: usize,
    pub priced: usize,
    pub not_priced: usize,
    pub failed: usize,
}

/// A run over a collection, finished or not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValueRun {
    pub started: Date,
    pub groups: Vec<RunGroup>,
    /// What every sitting of the run has cost.
    pub cost: Picodollars,
    /// Whether the cost of every request is known.
    pub cost_known: bool,
}

/// What tells two lookups to be of one issue's page of sales: all of an
/// edition but the copy's condition.
fn edition_key(facts: &Facts) -> impl PartialEq + '_ {
    (
        (
            facts.series.to_lowercase(),
            facts.start_year,
            facts.volume,
            facts.number.as_str(),
        ),
        (
            facts.variant.to_lowercase(),
            facts.printing,
            facts.distribution,
            facts.published,
            facts.binding,
        ),
    )
}

impl ValueRun {
    /// A run over the copies of a collection that are in `scope`.
    pub fn new(copies: &[OwnedCopy], scope: &Scope, started: Date) -> Self {
        Self {
            started,
            groups: groups(copies, scope)
                .into_iter()
                .take(MAX_GROUPS)
                .map(|group| RunGroup {
                    facts: group.facts,
                    tier: group.tier,
                    copies: group
                        .copies
                        .iter()
                        .map(|&at| RunCopy {
                            copy_id: copies[at].copy_id,
                            line: copies[at].line,
                            signatures: copies[at].signatures.clone(),
                            signed_as_sold: false,
                        })
                        .collect(),
                    state: State::Pending,
                    priced_on: None,
                    review: Review::default(),
                })
                .collect(),
            cost: Picodollars(0),
            cost_known: true,
        }
    }

    pub fn counts(&self) -> Counts {
        let mut counts = Counts::default();
        for group in &self.groups {
            match group.state {
                State::Pending => counts.pending += 1,
                State::Priced(_) => counts.priced += 1,
                State::NotPriced { .. } => counts.not_priced += 1,
                State::Failed(_) => counts.failed += 1,
            }
        }
        counts
    }

    /// Makes every failed lookup one still to do.
    pub fn retry_failed(&mut self) {
        for group in &mut self.groups {
            if matches!(group.state, State::Failed(_)) {
                group.state = State::Pending;
            }
        }
    }

    /// Makes one lookup one still to do. What the owner decided about
    /// its last answer goes with that answer; what they answered stays.
    pub fn retry(&mut self, index: usize) {
        if let Some(group) = self.groups.get_mut(index) {
            group.state = State::Pending;
            group.priced_on = None;
            group.review.include = None;
            group.review.range = None;
        }
    }

    /// Takes the owner's answer to the question a lookup asked and makes
    /// the lookup one still to do, to be told the answer. Returns
    /// whether it did: there must be a question and an answer.
    pub fn answer(&mut self, index: usize, answer: &str) -> bool {
        let answer = clean(answer, MAX_ANSWER);
        let Some(group) = self.groups.get_mut(index) else {
            return false;
        };
        let question = match &group.state {
            State::Priced(value) if !value.question.is_empty() => value.question.clone(),
            _ => return false,
        };
        if answer.is_empty() {
            return false;
        }
        group.review.answered = Some((question, answer));
        self.retry(index);
        true
    }

    /// Sets a range of the owner's own for a lookup, in cents, which
    /// then goes into the values file unless they say otherwise; `None`
    /// goes back to the lookup's. Returns whether the range is one.
    pub fn set_range(&mut self, index: usize, range: Option<(i64, i64)>, today: Date) -> bool {
        let Some(group) = self.groups.get_mut(index) else {
            return false;
        };
        match range {
            Some((low, high)) if 0 <= low && low <= high && high <= MAX_CENTS => {
                group.review.range = Some(OwnRange {
                    low_cents: low,
                    high_cents: high,
                    set_on: today,
                });
            }
            Some(_) => return false,
            None => group.review.range = None,
        }
        group.review.include = None;
        true
    }

    /// Says whether a lookup's value goes into the values file.
    pub fn include(&mut self, index: usize, include: bool) {
        if let Some(group) = self.groups.get_mut(index) {
            group.review.include = Some(include);
        }
    }

    /// Says whether a copy's edition only exists signed.
    pub fn set_signed_as_sold(&mut self, copy_id: Uuid, signed_as_sold: bool) {
        for copy in self.groups.iter_mut().flat_map(|g| &mut g.copies) {
            if copy.copy_id == copy_id {
                copy.signed_as_sold = signed_as_sold;
            }
        }
    }

    /// The page of sales an earlier lookup of the same edition found.
    fn page_for(&self, index: usize) -> Option<String> {
        let key = edition_key(&self.groups[index].facts);
        self.groups.iter().find_map(|group| match &group.state {
            State::Priced(value) if edition_key(&group.facts) == key => value.page.clone(),
            _ => None,
        })
    }

    /// What the lookups still to do should and at most can cost.
    pub fn estimate(&self, price: &Price, today: Date) -> crate::cost::Estimate {
        self.groups
            .iter()
            .filter(|group| group.state == State::Pending)
            .fold(crate::cost::Estimate::default(), |sum, group| {
                sum.plus(estimate_value(
                    price,
                    &ValueSettings::of(group.tier, &group.facts, today),
                ))
            })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    version: u32,
    started: String,
    cost: i64,
    cost_known: bool,
    groups: Vec<SavedGroup>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedGroup {
    facts: SavedFacts,
    tier: String,
    copies: Vec<SavedCopy>,
    state: String,
    priced_on: Option<String>,
    why: String,
    research: String,
    value: Option<SavedValue>,
    include: Option<bool>,
    own_range: Option<SavedRange>,
    answered: Option<SavedAnswer>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedRange {
    low_cents: i64,
    high_cents: i64,
    set_on: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedAnswer {
    question: String,
    answer: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedFacts {
    series: String,
    start_year: Option<u16>,
    volume: Option<u32>,
    publisher: String,
    category: String,
    number: String,
    cover_date: String,
    variant: String,
    printing: Option<u32>,
    distribution: String,
    published: String,
    binding: String,
    grade: String,
    grade_type: String,
    label: String,
    pedigree: String,
    page_quality: String,
    book_condition: String,
    key_reason: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedCopy {
    copy_id: String,
    line: u64,
    signatures: Vec<SavedSignature>,
    signed_as_sold: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedSignature {
    name: String,
    verification: String,
    sketch: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedSource {
    url: String,
    title: String,
    cited_text: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedValue {
    low_cents: i64,
    high_cents: i64,
    basis: String,
    confidence: String,
    newest_sale: String,
    edition: String,
    note: String,
    question: String,
    signed_sales: String,
    difference: String,
    sources: Vec<SavedSource>,
    used: Vec<usize>,
    page: Option<String>,
    accepted: bool,
    flags: Vec<String>,
}

fn tier_code(tier: Tier) -> &'static str {
    match tier {
        Tier::A => "a",
        Tier::B => "b",
        Tier::C => "c",
    }
}

fn confidence_code(confidence: Confidence) -> &'static str {
    match confidence {
        Confidence::High => "high",
        Confidence::Medium => "medium",
        Confidence::Low => "low",
    }
}

fn shown<T: ToString>(value: Option<T>) -> String {
    value.map(|v| v.to_string()).unwrap_or_default()
}

fn saved_facts(facts: &Facts) -> SavedFacts {
    let code = |code: Option<&'static str>| code.unwrap_or_default().to_owned();
    SavedFacts {
        series: facts.series.clone(),
        start_year: facts.start_year,
        volume: facts.volume,
        publisher: facts.publisher.clone(),
        category: code(facts.category.map(Category::code)),
        number: facts.number.clone(),
        cover_date: shown(facts.cover_date),
        variant: facts.variant.clone(),
        printing: facts.printing,
        distribution: code(facts.distribution.map(Distribution::code)),
        published: shown(facts.published),
        binding: code(facts.binding.map(Binding::code)),
        grade: shown(facts.grade),
        grade_type: code(facts.grade_type.map(GradeType::code)),
        label: facts.label.clone(),
        pedigree: facts.pedigree.clone(),
        page_quality: code(facts.page_quality),
        book_condition: code(facts.book_condition),
        key_reason: facts.key_reason.clone(),
    }
}

fn saved_value(value: &Valuation) -> SavedValue {
    SavedValue {
        low_cents: value.low_cents,
        high_cents: value.high_cents,
        basis: value.basis.code().to_owned(),
        confidence: confidence_code(value.confidence).to_owned(),
        newest_sale: shown(value.newest_sale),
        edition: value.edition.clone(),
        note: value.note.clone(),
        question: value.question.clone(),
        signed_sales: value.signed_sales.clone(),
        difference: value.difference.clone(),
        sources: value
            .sources
            .iter()
            .map(|s| SavedSource {
                url: s.url.clone(),
                title: s.title.clone(),
                cited_text: s.cited_text.clone(),
            })
            .collect(),
        used: value.used.clone(),
        page: value.page.clone(),
        accepted: value.accepted,
        flags: value.flags.clone(),
    }
}

/// A code that is blank, or one of those `read` knows.
fn coded<T>(code: &str, read: impl Fn(&str) -> Option<T>) -> Result<Option<T>, String> {
    if code.is_empty() {
        return Ok(None);
    }
    read(code)
        .map(Some)
        .ok_or_else(|| format!("\u{201c}{}\u{201d} is not known", clean(code, 40)))
}

fn facts(saved: SavedFacts) -> Result<Facts, String> {
    let one_of = |list: &'static [&'static str]| {
        move |code: &str| list.iter().copied().find(|known| *known == code)
    };
    Ok(Facts {
        series: clean(&saved.series, 200),
        start_year: saved.start_year,
        volume: saved.volume,
        publisher: clean(&saved.publisher, 200),
        category: coded(&saved.category, Category::from_code)?,
        number: clean(&saved.number, 64),
        cover_date: coded(&saved.cover_date, cover_date)?,
        variant: clean(&saved.variant, 200),
        printing: saved.printing,
        distribution: coded(&saved.distribution, Distribution::from_code)?,
        published: coded(&saved.published, |text| PartialDate::from_str(text).ok())?,
        binding: coded(&saved.binding, Binding::from_code)?,
        grade: coded(&saved.grade, Grade::parse)?,
        grade_type: coded(&saved.grade_type, GradeType::from_code)?,
        label: clean(&saved.label, 200),
        pedigree: clean(&saved.pedigree, 200),
        page_quality: coded(&saved.page_quality, one_of(&PAGE_QUALITIES))?,
        book_condition: coded(&saved.book_condition, one_of(&BOOK_CONDITIONS))?,
        key_reason: clean(&saved.key_reason, 500),
    })
}

/// A kept value, held to what a lookup could have produced: a file that
/// has been altered must not slip in a range no lookup would pass.
fn value(saved: SavedValue, research: &str) -> Result<Valuation, String> {
    let range = 0 <= saved.low_cents
        && saved.low_cents <= saved.high_cents
        && saved.high_cents <= MAX_CENTS;
    if !range {
        return Err("a kept range is not one".into());
    }
    let basis = Basis::from_code(&saved.basis).ok_or("a kept value's basis is not known")?;
    let confidence = match saved.confidence.as_str() {
        "high" => Confidence::High,
        "medium" => Confidence::Medium,
        "low" => Confidence::Low,
        _ => return Err("a kept value's confidence is not known".into()),
    };
    if saved.used.iter().any(|at| *at >= saved.sources.len()) {
        return Err("a kept value names a source it does not have".into());
    }
    if basis != Basis::Estimate && saved.used.is_empty() {
        return Err("a kept value rests on sales with no source".into());
    }
    let question = clean(&saved.question, 500);
    let may_be_accepted = basis.is_sales() && confidence != Confidence::Low && question.is_empty();
    if saved.accepted && !may_be_accepted {
        return Err("a kept value is ticked that no lookup would tick".into());
    }
    let page = match saved.page {
        None => None,
        Some(page) => Some(
            price_page(&page)
                .ok_or("a kept page of sales is not one")?
                .to_owned(),
        ),
    };
    Ok(Valuation {
        low_cents: saved.low_cents,
        high_cents: saved.high_cents,
        basis,
        confidence,
        newest_sale: coded(&saved.newest_sale, cover_date)?,
        edition: clean(&saved.edition, 300),
        note: clean(&saved.note, 500),
        question,
        signed_sales: clean(&saved.signed_sales, 500),
        difference: clean(&saved.difference, 500),
        sources: saved
            .sources
            .into_iter()
            .take(100)
            .map(|s| Source {
                url: clean(&s.url, 2_000),
                title: clean(&s.title, 300),
                cited_text: clean(&s.cited_text, 3_000),
            })
            .collect(),
        used: saved.used,
        page,
        accepted: saved.accepted,
        flags: saved.flags.iter().take(20).map(|f| clean(f, 700)).collect(),
        research: clean(research, 20_000),
    })
}

fn group(saved: SavedGroup) -> Result<RunGroup, String> {
    let tier = match saved.tier.as_str() {
        "a" => Tier::A,
        "b" => Tier::B,
        "c" => Tier::C,
        _ => return Err("a kept lookup's tier is not known".into()),
    };
    let mut copies = Vec::new();
    for copy in saved.copies {
        let mut signatures = Vec::new();
        for signature in copy.signatures {
            signatures.push(Signature {
                name: clean(&signature.name, 200),
                verification: Verification::from_code(&signature.verification)
                    .ok_or("a kept signature's verification is not known")?,
                sketch: signature.sketch,
            });
        }
        copies.push(RunCopy {
            copy_id: Uuid::parse_str(&copy.copy_id).map_err(|_| "a kept copy has no id")?,
            line: copy.line,
            signatures,
            signed_as_sold: copy.signed_as_sold,
        });
    }
    if copies.is_empty() {
        return Err("a kept lookup answers for no copy".into());
    }
    let why = clean(&saved.why, 700);
    let state = match (saved.state.as_str(), saved.value) {
        ("pending", None) => State::Pending,
        ("priced", Some(kept)) => State::Priced(Box::new(value(kept, &saved.research)?)),
        ("not_priced", None) => State::NotPriced {
            why,
            research: clean(&saved.research, 20_000),
        },
        ("failed", None) => State::Failed(why),
        _ => return Err("a kept lookup's state is not known".into()),
    };
    let priced_on = match saved.priced_on {
        None => None,
        Some(day) => Some(day.parse::<Date>().map_err(|e| e.to_string())?),
    };
    if matches!(state, State::Priced(_)) != priced_on.is_some() {
        return Err("a kept value has no date, or a date has no value".into());
    }
    let range = match saved.own_range {
        None => None,
        Some(own) => {
            let is_one = 0 <= own.low_cents
                && own.low_cents <= own.high_cents
                && own.high_cents <= MAX_CENTS;
            if !is_one {
                return Err("a kept range of the owner's is not one".into());
            }
            Some(OwnRange {
                low_cents: own.low_cents,
                high_cents: own.high_cents,
                set_on: own.set_on.parse::<Date>().map_err(|e| e.to_string())?,
            })
        }
    };
    let answered = match saved.answered {
        None => None,
        Some(kept) => {
            let (question, answer) = (clean(&kept.question, 500), clean(&kept.answer, MAX_ANSWER));
            if question.is_empty() || answer.is_empty() {
                return Err("a kept answer has no question, or a question no answer".into());
            }
            Some((question, answer))
        }
    };
    Ok(RunGroup {
        facts: facts(saved.facts)?,
        tier,
        copies,
        state,
        priced_on,
        review: Review {
            include: saved.include,
            range,
            answered,
        },
    })
}

impl ValueRun {
    /// The run as the text it is kept as.
    pub fn to_json(&self) -> String {
        let groups = self
            .groups
            .iter()
            .map(|group| {
                let (state, why, research, value) = match &group.state {
                    State::Pending => ("pending", "", "", None),
                    State::Priced(value) => (
                        "priced",
                        "",
                        value.research.as_str(),
                        Some(saved_value(value)),
                    ),
                    State::NotPriced { why, research } => {
                        ("not_priced", why.as_str(), research.as_str(), None)
                    }
                    State::Failed(why) => ("failed", why.as_str(), "", None),
                };
                SavedGroup {
                    facts: saved_facts(&group.facts),
                    tier: tier_code(group.tier).to_owned(),
                    copies: group
                        .copies
                        .iter()
                        .map(|copy| SavedCopy {
                            copy_id: copy.copy_id.to_string(),
                            line: copy.line,
                            signatures: copy
                                .signatures
                                .iter()
                                .map(|s| SavedSignature {
                                    name: s.name.clone(),
                                    verification: s.verification.code().to_owned(),
                                    sketch: s.sketch,
                                })
                                .collect(),
                            signed_as_sold: copy.signed_as_sold,
                        })
                        .collect(),
                    state: state.to_owned(),
                    priced_on: group.priced_on.map(|day| day.to_string()),
                    why: why.to_owned(),
                    research: research.to_owned(),
                    value,
                    include: group.review.include,
                    own_range: group.review.range.map(|own| SavedRange {
                        low_cents: own.low_cents,
                        high_cents: own.high_cents,
                        set_on: own.set_on.to_string(),
                    }),
                    answered: group.review.answered.as_ref().map(|(question, answer)| {
                        SavedAnswer {
                            question: question.clone(),
                            answer: answer.clone(),
                        }
                    }),
                }
            })
            .collect();
        serde_json::to_string(&File {
            version: VERSION,
            started: self.started.to_string(),
            cost: self.cost.0,
            cost_known: self.cost_known,
            groups,
        })
        .expect("a run of text and whole numbers is always JSON")
    }

    /// Reads a kept run as strictly as it was written: anything in it
    /// that no run could hold makes the whole file unreadable.
    pub fn from_json(text: &str) -> Result<Self, String> {
        let file: File = serde_json::from_str(text).map_err(|e| clean(&e.to_string(), 300))?;
        if file.version != VERSION {
            return Err(format!("run file version {} is not known", file.version));
        }
        if file.groups.len() > MAX_GROUPS || file.cost < 0 {
            return Err("the run file cannot be used".into());
        }
        let mut seen = HashSet::new();
        let mut groups = Vec::new();
        for saved in file.groups {
            let group = group(saved)?;
            if !group.copies.iter().all(|copy| seen.insert(copy.copy_id)) {
                return Err("a copy is in the run file twice".into());
            }
            groups.push(group);
        }
        Ok(Self {
            started: file.started.parse().map_err(|_| "the run has no date")?,
            groups,
            cost: Picodollars(file.cost),
            cost_known: file.cost_known,
        })
    }

    /// Writes the run at `path`, readable and writable by the owner
    /// only, whole or not at all.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
        write_private(path, self.to_json().as_bytes())
    }

    /// The run kept at `path`; none if there is no file.
    pub fn load(path: &Path) -> Result<Option<Self>, String> {
        let file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.to_string()),
        };
        let mut text = String::new();
        file.take(MAX_FILE_BYTES + 1)
            .read_to_string(&mut text)
            .map_err(|e| e.to_string())?;
        if u64::try_from(text.len()).unwrap_or(u64::MAX) > MAX_FILE_BYTES {
            return Err("the run file is too large".into());
        }
        Self::from_json(&text).map(Some)
    }
}

/// How one sitting of a run goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ValueOptions {
    /// The day of the sitting, which dates the values it finds.
    pub today: Date,
    /// Lookups made at once, two at most.
    pub workers: usize,
    /// A cost this sitting must not pass, and the model's prices, by
    /// which the most a lookup can cost is set aside as it starts.
    /// `None` for no limit.
    pub cost_limit: Option<(Picodollars, Price)>,
}

impl ValueOptions {
    pub fn new(today: Date) -> Self {
        Self {
            today,
            workers: DEFAULT_WORKERS,
            cost_limit: None,
        }
    }
}

/// What happens to one lookup, by its place in the run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValueEvent {
    Started(usize),
    /// Ended, in the state the run now holds for it.
    Finished {
        index: usize,
        spent: Spent,
    },
}

/// Why a sitting ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stopped {
    /// Nothing is left to do.
    Done,
    Cancelled,
    /// The next lookup could have passed the cost limit.
    CostLimit,
    /// The provider refused the key or the account.
    Refused(String),
    /// Several lookups in a row failed; the last one's reason.
    Failing(String),
    /// The run could not be written, so nothing more was spent on
    /// results that might be lost.
    NotSaved(String),
}

/// A sitting's totals.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValueSummary {
    pub priced: usize,
    pub not_priced: usize,
    pub failed: usize,
    pub spent: Spent,
    pub stopped: Stopped,
}

struct Sitting {
    under_way: HashSet<usize>,
    set_aside: i64,
    failures_in_a_row: usize,
    summary: ValueSummary,
    stopped: Option<Stopped>,
}

fn failure_text(error: &LookupError) -> String {
    clean(&error.to_string(), 700)
}

/// Makes the lookups a run still has to do, a few at a time, writing
/// the run through `save` after each. Returns when nothing is left,
/// `cancel` is set, or the sitting has reason to stop; lookups under
/// way are finished first and are kept.
pub fn run_values(
    provider: &(dyn Provider + Sync),
    run: &Mutex<ValueRun>,
    options: &ValueOptions,
    cancel: &AtomicBool,
    save: &(dyn Fn(&ValueRun) -> std::io::Result<()> + Sync),
    event: &(dyn Fn(ValueEvent) + Sync),
) -> ValueSummary {
    let sitting = Mutex::new(Sitting {
        under_way: HashSet::new(),
        set_aside: 0,
        failures_in_a_row: 0,
        summary: ValueSummary {
            priced: 0,
            not_priced: 0,
            failed: 0,
            spent: Spent::default(),
            stopped: Stopped::Done,
        },
        stopped: None,
    });
    let most = |settings: &ValueSettings| {
        options
            .cost_limit
            .map_or(0, |(_, price)| estimate_value(&price, settings).most.0)
    };
    let workers = options.workers.clamp(1, MAX_WORKERS);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    // The run's lock is always taken before the sitting's.
                    let (index, facts, tier, page, answered, settings) = {
                        let run = run.lock().unwrap_or_else(|e| e.into_inner());
                        let mut s = sitting.lock().unwrap_or_else(|e| e.into_inner());
                        if s.stopped.is_some() {
                            break;
                        }
                        if cancel.load(Ordering::Relaxed) {
                            s.stopped = Some(Stopped::Cancelled);
                            break;
                        }
                        let next = run.groups.iter().enumerate().find(|(index, group)| {
                            group.state == State::Pending && !s.under_way.contains(index)
                        });
                        let Some((index, group)) = next else {
                            break;
                        };
                        let settings = ValueSettings::of(group.tier, &group.facts, options.today);
                        let reserve = most(&settings);
                        let affordable = options.cost_limit.is_none_or(|(limit, _)| {
                            s.summary
                                .spent
                                .cost
                                .0
                                .saturating_add(s.set_aside)
                                .saturating_add(reserve)
                                <= limit.0
                        });
                        if !affordable {
                            s.stopped = Some(Stopped::CostLimit);
                            break;
                        }
                        s.set_aside = s.set_aside.saturating_add(reserve);
                        s.under_way.insert(index);
                        (
                            index,
                            group.facts.clone(),
                            group.tier,
                            run.page_for(index),
                            group.review.answered.clone(),
                            settings,
                        )
                    };
                    event(ValueEvent::Started(index));
                    let mut spent = Spent::default();
                    let result = value_copy(
                        provider,
                        &Subject {
                            facts: &facts,
                            tier,
                            page: page.as_deref(),
                            answered: answered
                                .as_ref()
                                .map(|(question, answer)| (question.as_str(), answer.as_str())),
                        },
                        &settings,
                        cancel,
                        &mut spent,
                    );
                    {
                        let mut run = run.lock().unwrap_or_else(|e| e.into_inner());
                        let mut s = sitting.lock().unwrap_or_else(|e| e.into_inner());
                        s.under_way.remove(&index);
                        s.set_aside = s.set_aside.saturating_sub(most(&settings));
                        s.summary.spent.add(spent);
                        run.cost = Picodollars(run.cost.0.saturating_add(spent.cost.0));
                        run.cost_known &= spent.cost_known;
                        let failed = result.is_err();
                        let group = &mut run.groups[index];
                        match result {
                            Ok(Valued::Priced(value)) => {
                                group.state = State::Priced(value);
                                group.priced_on = Some(options.today);
                                s.summary.priced += 1;
                            }
                            Ok(Valued::NotPriced { why, research }) => {
                                group.state = State::NotPriced { why, research };
                                s.summary.not_priced += 1;
                            }
                            // A lookup cut short by the owner is still
                            // to do, not one that failed.
                            Err(LookupError::Failed(Failure::Cancelled)) => {
                                s.stopped.get_or_insert(Stopped::Cancelled);
                            }
                            Err(error) => {
                                let why = failure_text(&error);
                                group.state = State::Failed(why.clone());
                                s.summary.failed += 1;
                                s.failures_in_a_row += 1;
                                if matches!(error, LookupError::Failed(Failure::Refused(_))) {
                                    s.stopped.get_or_insert(Stopped::Refused(why));
                                } else if s.failures_in_a_row >= MAX_FAILURES_IN_A_ROW {
                                    s.stopped.get_or_insert(Stopped::Failing(why));
                                }
                            }
                        }
                        if !failed {
                            s.failures_in_a_row = 0;
                        }
                        if let Err(error) = save(&run) {
                            s.stopped
                                .get_or_insert(Stopped::NotSaved(clean(&error.to_string(), 300)));
                        }
                    }
                    event(ValueEvent::Finished { index, spent });
                }
            });
        }
    });
    let sitting = sitting.into_inner().unwrap_or_else(|e| e.into_inner());
    ValueSummary {
        stopped: sitting.stopped.unwrap_or(Stopped::Done),
        ..sitting.summary
    }
}
