//! Pricing one copy, and researching one signer, in the same kind of
//! steps a book is looked up in:
//!
//! 1. Research: with web search and page reading, find dated sales of
//!    the copy's edition at its grade. The provider reports which pages
//!    were cited.
//! 2. Structure: without tools, turn the report into a range under a
//!    schema. The range names its sources by number from the cited
//!    pages, so it can only rest on a page actually cited.
//! 3. Check: a separate request compares the range with what the cited
//!    pages showed.
//! 4. Code: the range must be one, a range said to rest on sales needs a
//!    cited page, and only one that rests on recent sales goes into the
//!    values file without the owner's look.
//!
//! A request is built from [`Facts`] alone, which has no place for what
//! must stay on the machine.

use std::sync::atomic::AtomicBool;

use serde::Deserialize;
use serde_json::{Value as Json, json};

use crate::cost::{Estimate, Planned, Price};
use crate::date::{CoverDate, Date};
use crate::lookup::{
    Effort, LookupError, Provider, Research, ResearchRequest, SchemaRequest, Sites, Source, Spent,
    clean, cleaned, effort_note, notes, reply, source_index,
};
use crate::model::{Category, Confidence, GradeType};
use crate::money::parse_cents;

use super::file::{Basis, dollars};
use super::plan::{Facts, Tier};
use super::prompts;
use super::signers::Signer;

/// The most a step may write, thinking included.
const RESEARCH_TOKENS: u32 = 16_000;
const STRUCTURE_TOKENS: u32 = 8_000;
const CHECK_TOKENS: u32 = 6_000;

/// The most tokens kept of a page of sales. A raw copy's sales come
/// first on the page; a slab's are under its grade, anywhere down a page
/// that for a much-traded issue runs past a hundred thousand tokens.
const RAW_PAGE_TOKENS: u32 = 10_000;
const SLAB_PAGE_TOKENS: u32 = 100_000;

/// No comic is taken to be worth more than this: ten million dollars,
/// in cents. A larger figure is a misreading.
const MAX_CENTS: i64 = 10_000_000 * 100;
/// The largest share of a dear book's price a signature is taken to
/// add, in percent.
const MAX_PERCENT: u32 = 200;
/// The most sources a range may name.
const MAX_USED: usize = 30;
/// The longest answer of the owner's a request carries, in characters.
pub const MAX_ANSWER: usize = 300;

/// How much one copy's pricing may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ValueSettings {
    pub max_searches: u32,
    pub max_pages: u32,
    /// The most tokens kept of one page read whole.
    pub page_tokens: u32,
    pub effort: Effort,
    /// The day of the run, which a sale cannot be later than.
    pub today: Date,
}

impl ValueSettings {
    /// What a copy of this tier is worth looking up with.
    pub fn of(tier: Tier, facts: &Facts, today: Date) -> Self {
        let slab = facts.grade_type.is_some_and(GradeType::is_company);
        let (max_searches, max_pages, effort) = match tier {
            // Everything a request has read is read again at each of
            // its later steps, so a second long page or a third search
            // after one costs several times what the first did.
            Tier::A if slab => (2, 1, Effort::High),
            Tier::A => (3, 2, Effort::High),
            Tier::B => (2, 2, Effort::Medium),
            Tier::C => (1, 1, Effort::Medium),
        };
        Self {
            max_searches,
            max_pages,
            page_tokens: if slab {
                SLAB_PAGE_TOKENS
            } else {
                RAW_PAGE_TOKENS
            },
            effort,
            today,
        }
    }
}

/// What each step of pricing a copy is expected to use, for the estimate
/// before a run. The research's figures are from requests on Opus 5.5
/// on 2026-12-26: about 35,000 tokens a search, and a page read again
/// at every step the research takes after reading it.
pub fn planned_value(settings: &ValueSettings) -> [Planned; 3] {
    let searches = u64::from(settings.max_searches);
    let pages = u64::from(settings.max_pages);
    let thinking = match settings.effort {
        Effort::High => 2,
        Effort::Low | Effort::Medium => 1,
    };
    [
        Planned {
            input_tokens: 2_000,
            likely_output_tokens: 3_000 * thinking,
            most_output_tokens: u64::from(RESEARCH_TOKENS),
            likely_searches: searches.min(1),
            most_searches: searches,
            tokens_per_search: 35_000,
            likely_pages: pages.min(1),
            most_pages: pages,
            tokens_per_page: u64::from(settings.page_tokens) * (searches + pages - 1).max(1),
            images: 0,
        },
        Planned {
            input_tokens: 5_000,
            likely_output_tokens: 1_500 * thinking,
            most_output_tokens: u64::from(STRUCTURE_TOKENS),
            ..Planned::default()
        },
        Planned {
            input_tokens: 5_000,
            likely_output_tokens: 800 * thinking,
            most_output_tokens: u64::from(CHECK_TOKENS),
            ..Planned::default()
        },
    ]
}

/// What pricing one copy should and at most can cost.
pub fn estimate_value(price: &Price, settings: &ValueSettings) -> Estimate {
    planned_value(settings)
        .iter()
        .fold(Estimate::default(), |sum, step| {
            sum.plus(step.estimate(price))
        })
}

/// The address, if it is one of a PriceCharting issue page. An address
/// kept from one lookup is given to the next of the same issue, and it
/// came from a provider's answer: only this one shape of it is ever put
/// into a request.
pub fn price_page(address: &str) -> Option<&str> {
    let path = address.strip_prefix("https://www.pricecharting.com/game/")?;
    let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '/';
    (!path.is_empty() && path.len() <= 300 && path.chars().all(plain)).then_some(address)
}

/// A copy's range and what it rests on, for the owner's review.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Valuation {
    pub low_cents: i64,
    pub high_cents: i64,
    pub basis: Basis,
    pub confidence: Confidence,
    /// The month of the newest sale the range rests on.
    pub newest_sale: Option<CoverDate>,
    /// The edition and condition the research priced, in its words.
    pub edition: String,
    pub note: String,
    /// What the owner should check, where the price turns on it.
    pub question: String,
    /// Sales of signed copies the research saw, kept out of the range.
    pub signed_sales: String,
    /// A fact of the record that the pages show to be otherwise: a
    /// correction to the collection, not to the price.
    pub difference: String,
    /// The pages the research cited.
    pub sources: Vec<Source>,
    /// Which of them the range rests on, by their places in `sources`.
    pub used: Vec<usize>,
    /// The issue's page of sales, to start the next lookup of it from.
    pub page: Option<String>,
    /// Whether the value goes into the values file without the owner's
    /// look: only a range resting on sales, that nothing doubts.
    pub accepted: bool,
    /// What the checks changed or doubted, each said plainly.
    pub flags: Vec<String>,
    /// The research's report, for the owner to read.
    pub research: String,
}

/// What pricing a copy came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Valued {
    Priced(Box<Valuation>),
    /// The research gave no range, and why.
    NotPriced {
        why: String,
        research: String,
    },
}

fn object(properties: Json, required: &[&str]) -> Json {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

fn confidence() -> Json {
    json!({"type": "string", "enum": ["high", "medium", "low"]})
}

/// What the structuring step answers. What the range rests on comes
/// before the range, so the figures are written with it in mind.
pub(crate) fn value_schema() -> Json {
    let bases: Vec<&str> = Basis::ALL.iter().map(|b| b.code()).collect();
    object(
        json!({
            "status": {"type": "string", "enum": ["priced", "not_priced"]},
            "edition": {"type": "string"},
            "sources": {"type": "array", "items": {"type": "integer"}},
            "newest_sale": {"type": "string"},
            "basis": {"type": "string", "enum": bases},
            "low": {"type": "string"},
            "high": {"type": "string"},
            "confidence": confidence(),
            "note": {"type": "string"},
            "question": {"type": "string"},
            "signed_sales": {"type": "string"},
            "difference": {"type": "string"},
        }),
        &[
            "status",
            "edition",
            "sources",
            "newest_sale",
            "basis",
            "low",
            "high",
            "confidence",
            "note",
            "question",
            "signed_sales",
            "difference",
        ],
    )
}

/// What the check step answers.
pub(crate) fn check_schema() -> Json {
    object(
        json!({
            "verdict": {"type": "string", "enum": ["supported", "doubtful", "unsupported"]},
            "problem": {"type": "string"},
        }),
        &["verdict", "problem"],
    )
}

/// What the signer's structuring step answers.
pub(crate) fn signer_schema() -> Json {
    object(
        json!({
            "status": {"type": "string", "enum": ["found", "not_found"]},
            "sources": {"type": "array", "items": {"type": "integer"}},
            "rests_on": {"type": "string"},
            "slab_low": {"type": "string"},
            "slab_high": {"type": "string"},
            "slab_percent": {"type": "integer"},
            "certificate_low": {"type": "string"},
            "certificate_high": {"type": "string"},
            "confidence": confidence(),
        }),
        &[
            "status",
            "sources",
            "rests_on",
            "slab_low",
            "slab_high",
            "slab_percent",
            "certificate_low",
            "certificate_high",
            "confidence",
        ],
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Sureness {
    High,
    Medium,
    Low,
}

impl From<Sureness> for Confidence {
    fn from(s: Sureness) -> Self {
        match s {
            Sureness::High => Self::High,
            Sureness::Medium => Self::Medium,
            Sureness::Low => Self::Low,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PricedStatus {
    Priced,
    NotPriced,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ValueAnswer {
    status: PricedStatus,
    edition: String,
    sources: Vec<i64>,
    newest_sale: String,
    basis: String,
    low: String,
    high: String,
    confidence: Sureness,
    note: String,
    question: String,
    signed_sales: String,
    difference: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Verdict {
    Supported,
    Doubtful,
    Unsupported,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckAnswer {
    verdict: Verdict,
    problem: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum FoundStatus {
    Found,
    NotFound,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SignerAnswer {
    status: FoundStatus,
    sources: Vec<i64>,
    rests_on: String,
    slab_low: String,
    slab_high: String,
    slab_percent: i64,
    certificate_low: String,
    certificate_high: String,
    confidence: Sureness,
}

/// The copy as the steps are told it: the facts a price turns on and
/// nothing else.
fn describe(facts: &Facts) -> String {
    let mut text = String::from("The collector's copy:\n");
    let mut line = |label: &str, value: String| {
        if !value.is_empty() {
            text.push_str(&format!("{label}: {value}\n"));
        }
    };
    let shown = |value: Option<String>| value.unwrap_or_default();
    line("Series", facts.series.clone());
    line(
        "Series began",
        shown(facts.start_year.map(|y| y.to_string())),
    );
    line("Volume", shown(facts.volume.map(|v| v.to_string())));
    line("Publisher", facts.publisher.clone());
    line(
        "Kind of book",
        shown(facts.category.map(|c| {
            match c {
                Category::Comic => "comic",
                Category::Magazine => "magazine",
                Category::CollectedEdition => "collected edition",
            }
            .to_owned()
        })),
    );
    line("Issue number", facts.number.clone());
    line("Cover date", shown(facts.cover_date.map(|d| d.to_string())));
    line("Variant", facts.variant.clone());
    line("Printing", shown(facts.printing.map(|p| p.to_string())));
    line(
        "Distribution",
        shown(facts.distribution.map(|d| d.code().to_owned())),
    );
    line(
        "This edition came out",
        shown(facts.published.map(|d| d.to_string())),
    );
    line(
        "Binding",
        shown(facts.binding.map(|b| b.code().replace('_', " "))),
    );
    let grade = facts.grade.map(|g| g.to_string());
    let book = facts.book_condition.map(|c| c.replace('_', " "));
    let condition = match (facts.grade_type, grade, book) {
        (Some(company), Some(grade), _) if company.is_company() => {
            format!("a {} slab graded {grade}", company.code().to_uppercase())
        }
        (Some(company), None, _) if company.is_company() => format!(
            "a {} slab, its grade not recorded",
            company.code().to_uppercase()
        ),
        (_, Some(grade), _) => format!("a raw copy, the owner's own grade estimate {grade}"),
        (_, None, Some(book)) => format!("not graded; the owner calls its condition {book}"),
        (_, None, None) => "a raw copy, no grade recorded".to_owned(),
    };
    line("Condition", condition);
    line("Slab label", facts.label.clone());
    line("Pedigree", facts.pedigree.clone());
    line(
        "Page quality",
        shown(facts.page_quality.map(|q| q.replace('_', " "))),
    );
    line("Why the owner counts it a key", facts.key_reason.clone());
    text
}

fn effort_rule(tier: Tier) -> &'static str {
    match tier {
        Tier::A => prompts::EFFORT_VALUABLE,
        Tier::B => prompts::EFFORT_NOTABLE,
        Tier::C => prompts::EFFORT_COMMON,
    }
}

/// Dollars as a model writes them, in cents: digits with at most two
/// decimals. A sign or commas a model adds against its instructions are
/// passed over; anything else is refused.
fn cents(text: &str) -> Option<i64> {
    let digits: String = text
        .trim()
        .trim_start_matches('$')
        .chars()
        .filter(|c| *c != ',')
        .collect();
    parse_cents(&digits).ok().filter(|c| *c <= MAX_CENTS)
}

fn month(text: &str) -> Option<CoverDate> {
    let (year, month) = text.trim().split_once('-')?;
    if year.len() != 4 || month.len() != 2 {
        return None;
    }
    CoverDate::new(year.parse().ok()?, Some(month.parse().ok()?))
}

fn lowered(confidence: Confidence) -> Confidence {
    match confidence {
        Confidence::High => Confidence::Medium,
        Confidence::Medium | Confidence::Low => Confidence::Low,
    }
}

/// The places in `sources` an answer's numbers name, each once, in the
/// order given. A number that names no source is dropped.
fn used(numbers: &[i64], sources: &[Source]) -> Vec<usize> {
    let mut used = Vec::new();
    for number in numbers.iter().take(MAX_USED * 4) {
        if let Some(index) = source_index(*number, sources)
            && !used.contains(&index)
            && used.len() < MAX_USED
        {
            used.push(index);
        }
    }
    used
}

fn unreadable(why: &dyn std::fmt::Display) -> LookupError {
    LookupError::Unreadable(clean(&why.to_string(), 300))
}

/// Reads the structuring step's answer and holds it to the rules code
/// can check.
fn read_value(
    json: &str,
    research: &Research,
    settings: &ValueSettings,
) -> Result<Valued, LookupError> {
    let answer: ValueAnswer = serde_json::from_str(json).map_err(|e| unreadable(&e))?;
    let note = clean(&answer.note, 500);
    let report = clean(&research.text, 20_000);
    if answer.status == PricedStatus::NotPriced {
        return Ok(Valued::NotPriced {
            why: note,
            research: report,
        });
    }
    let (Some(low_cents), Some(high_cents)) = (cents(&answer.low), cents(&answer.high)) else {
        return Err(unreadable(&"its range is not two amounts in dollars"));
    };
    if low_cents > high_cents {
        return Err(unreadable(
            &"the low end of its range is above the high end",
        ));
    }
    let Some(mut basis) = Basis::from_code(&answer.basis) else {
        return Err(unreadable(
            &"what its range rests on is not one of the four",
        ));
    };
    let mut confidence = Confidence::from(answer.confidence);
    let mut flags = Vec::new();
    let used = used(&answer.sources, &research.sources);

    // A page must have been cited for a range to rest on sales or on
    // asking prices: what a model recalls of prices is not a source.
    if used.is_empty() && basis != Basis::Estimate {
        flags.push(format!(
            "said to rest on {}, but on no page the research cited, so it counts as an estimate",
            match basis {
                Basis::Asking => "asking prices",
                _ => "sales",
            }
        ));
        basis = Basis::Estimate;
    }
    let today = (settings.today.year(), settings.today.month());
    let mut newest_sale = month(&answer.newest_sale);
    if newest_sale.is_none() && !answer.newest_sale.trim().is_empty() {
        flags.push("the month of its newest sale could not be read".into());
    }
    if let Some(sale) = newest_sale
        && (sale.year(), sale.month().unwrap_or(1)) > today
    {
        flags.push(format!(
            "its newest sale was dated {sale}, which is yet to come"
        ));
        newest_sale = None;
    }
    if basis.is_sales() {
        match newest_sale {
            None => {
                flags.push("no dated sale was given for it".into());
                confidence = lowered(confidence);
            }
            // Sales from before last year say little of what a book
            // sells for now.
            Some(sale) if sale.year() < settings.today.year().saturating_sub(1) => {
                flags.push(format!("its newest sale is from {sale}"));
                confidence = lowered(confidence);
            }
            Some(_) => {}
        }
    }
    confidence = match basis {
        Basis::Estimate => Confidence::Low,
        // Sales that state no grade cannot match the copy's closely.
        Basis::Asking | Basis::SoldUngraded => confidence.min(Confidence::Medium),
        Basis::Sold | Basis::Interpolated => confidence,
    };
    let question = clean(&answer.question, 500);
    let page = used
        .iter()
        .map(|i| &research.sources[*i])
        .chain(research.sources.iter())
        .find_map(|s| price_page(&s.url))
        .map(str::to_owned);
    Ok(Valued::Priced(Box::new(Valuation {
        low_cents,
        high_cents,
        basis,
        confidence,
        newest_sale,
        edition: clean(&answer.edition, 300),
        note,
        accepted: basis.is_sales() && confidence != Confidence::Low && question.is_empty(),
        question,
        signed_sales: clean(&answer.signed_sales, 500),
        difference: clean(&answer.difference, 500),
        sources: research.sources.clone(),
        used,
        page,
        flags,
        research: report,
    })))
}

/// The answer as the check step is shown it.
fn answer_to_check(copy: &str, value: &Valuation, research: &Research) -> String {
    let cited = value
        .used
        .iter()
        .map(|i| format!("[{}]", i + 1))
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "{}\nThe answer:\nEdition priced: {}\nRange: {} to {}\nRests on: {}\nNewest sale: {}\n\
         Sources it names: {}\nNote: {}\n\n{}",
        copy,
        value.edition,
        dollars(value.low_cents),
        dollars(value.high_cents),
        value.basis.code(),
        value
            .newest_sale
            .map_or_else(|| "none".to_owned(), |sale| sale.to_string()),
        if cited.is_empty() { "none" } else { &cited },
        value.note,
        notes(research),
    )
}

fn apply_check(value: &mut Valuation, json: &str) {
    let Ok(answer) = serde_json::from_str::<CheckAnswer>(json) else {
        value.accepted = false;
        value
            .flags
            .push("not checked: the check's answer could not be read".into());
        return;
    };
    let problem = clean(&answer.problem, 500);
    match answer.verdict {
        Verdict::Supported => {}
        Verdict::Doubtful => {
            value.accepted = false;
            value.confidence = Confidence::Low;
            value.flags.push(format!("the check doubts it: {problem}"));
        }
        Verdict::Unsupported => {
            value.accepted = false;
            value.confidence = Confidence::Low;
            value.basis = Basis::Estimate;
            value.flags.push(format!(
                "the check found nothing cited that supports it, so it counts as an estimate: {problem}"
            ));
        }
    }
}

/// What one lookup prices.
#[derive(Clone, Copy, Debug)]
pub struct Subject<'a> {
    pub facts: &'a Facts,
    pub tier: Tier,
    /// The address of the issue's page of sales, if an earlier lookup
    /// found it.
    pub page: Option<&'a str>,
    /// A question an earlier lookup of the copy asked, and the owner's
    /// answer to it.
    pub answered: Option<(&'a str, &'a str)>,
}

impl<'a> Subject<'a> {
    pub fn new(facts: &'a Facts, tier: Tier) -> Self {
        Self {
            facts,
            tier,
            page: None,
            answered: None,
        }
    }

    /// The copy as every step is told it.
    fn told(&self) -> String {
        let mut text = describe(self.facts);
        if let Some((question, answer)) = self.answered {
            let (question, answer) = (clean(question, 500), clean(answer, MAX_ANSWER));
            if !question.is_empty() && !answer.is_empty() {
                text.push_str(
                    &prompts::ANSWERED
                        .replace("{question}", &question)
                        .replace("{answer}", &answer),
                );
            }
        }
        text
    }
}

/// Prices one copy as if unsigned. What every request spent is added to
/// `spent`, even when the lookup fails.
pub fn value_copy(
    provider: &dyn Provider,
    subject: &Subject<'_>,
    settings: &ValueSettings,
    cancel: &AtomicBool,
    spent: &mut Spent,
) -> Result<Valued, LookupError> {
    let copy = subject.told();
    let known = subject
        .page
        .and_then(price_page)
        .map_or_else(String::new, |page| {
            format!("\nThe issue's page of sales may be {page}\n")
        });
    let research = reply(
        provider.research(
            &ResearchRequest {
                system: format!(
                    "{}{}{}",
                    prompts::RESEARCH,
                    effort_rule(subject.tier),
                    prompts::REPORT
                ),
                images: Vec::new(),
                user: format!("{copy}{known}\nToday is {}.\n", settings.today),
                max_searches: settings.max_searches,
                max_pages: settings.max_pages,
                sites: Sites::Prices,
                page_tokens: settings.page_tokens,
                effort: settings.effort,
                max_tokens: RESEARCH_TOKENS,
            },
            cancel,
        ),
        spent,
    )?;
    let research = cleaned(research);
    let json = reply(
        provider.answer(
            &SchemaRequest {
                name: "value",
                system: prompts::STRUCTURE.into(),
                images: Vec::new(),
                user: format!("{copy}\n{}", notes(&research)),
                schema: value_schema(),
                effort: settings.effort,
                max_tokens: STRUCTURE_TOKENS,
            },
            cancel,
        ),
        spent,
    )?;
    let mut value = match read_value(&json, &research, settings)? {
        Valued::Priced(value) => value,
        not_priced => return Ok(not_priced),
    };
    let checked = provider.answer(
        &SchemaRequest {
            name: "value_check",
            system: prompts::CHECK.into(),
            images: Vec::new(),
            user: answer_to_check(&copy, &value, &research),
            schema: check_schema(),
            effort: settings.effort,
            max_tokens: CHECK_TOKENS,
        },
        cancel,
    );
    spent.add(checked.spent);
    match checked.answer {
        Ok(json) => apply_check(&mut value, &json),
        // A range nothing checked waits for the owner's look.
        Err(failure) => {
            value.accepted = false;
            value
                .flags
                .push(format!("not checked: {}", effort_note(&failure)));
        }
    }
    Ok(Valued::Priced(value))
}

/// How much a signer's research may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignerSettings {
    pub max_searches: u32,
    pub max_pages: u32,
    pub effort: Effort,
    pub today: Date,
}

impl SignerSettings {
    /// A signer is researched once and their premiums then touch every
    /// book they signed, so the research is given room, though each
    /// search past the fourth cost more than it found.
    pub fn thorough(today: Date) -> Self {
        Self {
            max_searches: 4,
            max_pages: 2,
            effort: Effort::High,
            today,
        }
    }
}

/// What researching a signer should and at most can cost.
pub fn estimate_signer(price: &Price, settings: &SignerSettings) -> Estimate {
    let searches = u64::from(settings.max_searches);
    let pages = u64::from(settings.max_pages);
    [
        Planned {
            input_tokens: 2_000,
            likely_output_tokens: 6_000,
            most_output_tokens: u64::from(RESEARCH_TOKENS),
            likely_searches: searches.min(4),
            most_searches: searches,
            tokens_per_search: 50_000,
            likely_pages: pages.min(1),
            most_pages: pages,
            tokens_per_page: u64::from(RAW_PAGE_TOKENS) * 3 / 2,
            images: 0,
        },
        Planned {
            input_tokens: 6_000,
            likely_output_tokens: 3_000,
            most_output_tokens: u64::from(STRUCTURE_TOKENS),
            ..Planned::default()
        },
    ]
    .iter()
    .fold(Estimate::default(), |sum, step| {
        sum.plus(step.estimate(price))
    })
}

/// A signer's researched premiums, for the owner to review before the
/// table takes them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignerFinding {
    /// The entry the table would take, named as the owner's records name
    /// the signer and dated the day of the research.
    pub signer: Signer,
    pub confidence: Confidence,
    pub sources: Vec<Source>,
    /// Which of them the premiums rest on.
    pub used: Vec<usize>,
    pub research: String,
}

/// What researching a signer came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignerOutcome {
    Found(Box<SignerFinding>),
    NotFound { why: String, research: String },
}

/// Researches what one signer's signature adds. The signer's name is
/// all of the collection the requests carry.
pub fn research_signer(
    provider: &dyn Provider,
    name: &str,
    settings: &SignerSettings,
    cancel: &AtomicBool,
    spent: &mut Spent,
) -> Result<SignerOutcome, LookupError> {
    let name = clean(name, 200);
    if name.is_empty() {
        return Err(unreadable(&"no signer was named"));
    }
    let asked = format!("The signer: {name}\nToday is {}.\n", settings.today);
    let research = reply(
        provider.research(
            &ResearchRequest {
                system: format!("{}{}", prompts::SIGNER_RESEARCH, prompts::SIGNER_REPORT),
                images: Vec::new(),
                user: asked.clone(),
                max_searches: settings.max_searches,
                max_pages: settings.max_pages,
                sites: Sites::Prices,
                page_tokens: RAW_PAGE_TOKENS,
                effort: settings.effort,
                max_tokens: RESEARCH_TOKENS,
            },
            cancel,
        ),
        spent,
    )?;
    let research = cleaned(research);
    let json = reply(
        provider.answer(
            &SchemaRequest {
                name: "signer",
                system: prompts::SIGNER_STRUCTURE.into(),
                images: Vec::new(),
                user: format!("{asked}\n{}", notes(&research)),
                schema: signer_schema(),
                effort: settings.effort,
                max_tokens: STRUCTURE_TOKENS,
            },
            cancel,
        ),
        spent,
    )?;
    let answer: SignerAnswer = serde_json::from_str(&json).map_err(|e| unreadable(&e))?;
    let report = clean(&research.text, 20_000);
    if answer.status == FoundStatus::NotFound {
        return Ok(SignerOutcome::NotFound {
            why: clean(&answer.rests_on, 500),
            research: report,
        });
    }
    let amounts = [
        &answer.slab_low,
        &answer.slab_high,
        &answer.certificate_low,
        &answer.certificate_high,
    ]
    .map(|text| cents(text));
    let [
        Some(slab_low),
        Some(slab_high),
        Some(certificate_low),
        Some(certificate_high),
    ] = amounts
    else {
        return Err(unreadable(&"a premium in it is not an amount in dollars"));
    };
    let Some(slab_percent) = u32::try_from(answer.slab_percent)
        .ok()
        .filter(|p| *p <= MAX_PERCENT)
    else {
        return Err(unreadable(&"its share of a book's price is out of range"));
    };
    let used = used(&answer.sources, &research.sources);
    let signer = Signer {
        name,
        slab_low,
        slab_high,
        slab_percent,
        certificate_low,
        certificate_high,
        rests_on: answer.rests_on,
        researched: settings.today.to_string(),
    };
    let Some(signer) = signer.checked() else {
        return Err(unreadable(&"a premium's low end is above its high end"));
    };
    Ok(SignerOutcome::Found(Box::new(SignerFinding {
        signer,
        // Premiums no cited page bears out are a guess, whatever the
        // answer calls them.
        confidence: if used.is_empty() {
            Confidence::Low
        } else {
            answer.confidence.into()
        },
        sources: research.sources,
        used,
        research: report,
    })))
}
