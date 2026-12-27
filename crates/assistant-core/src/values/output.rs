//! What a run comes to: each copy's value with what its signatures add,
//! the values file MyLongboxDB reads, and a second file for a person,
//! which holds everything MyLongboxDB has no place for.

use std::io::Write;

use crate::date::Date;
use crate::model::Confidence;
use crate::money::cents_string;

use super::file::{Basis, ValueRow, ValuesFileError, dollars, guarded, write_values_file};
use super::plan::{Facts, Tier};
use super::run::{RunCopy, RunGroup, State, ValueRun};
use super::signers::{Premium, PremiumKind, SignerTable, premium};

/// No copy's value is written above this, in cents.
const MAX_CENTS: i64 = 10_000_000 * 100;

/// The range a lookup's copies are valued at before any signature, and
/// what it rests on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settled {
    pub low_cents: i64,
    pub high_cents: i64,
    pub basis: Basis,
    pub confidence: Confidence,
    /// The day the value is dated.
    pub date: Date,
    /// Whether the range is the owner's own and not the lookup's.
    pub own: bool,
}

impl RunGroup {
    /// The range its copies are valued at, if it has one: the owner's
    /// where they set one, else the lookup's. A range the owner set for
    /// a book no lookup priced rests on nothing found, so it is an
    /// estimate.
    pub fn settled(&self) -> Option<Settled> {
        let found = match &self.state {
            State::Priced(value) => Some(value),
            _ => None,
        };
        match (self.review.range, found) {
            (Some(own), _) => Some(Settled {
                low_cents: own.low_cents,
                high_cents: own.high_cents,
                basis: found.map_or(Basis::Estimate, |value| value.basis),
                confidence: found.map_or(Confidence::Low, |value| value.confidence),
                date: own.set_on,
                own: true,
            }),
            (None, Some(value)) => Some(Settled {
                low_cents: value.low_cents,
                high_cents: value.high_cents,
                basis: value.basis,
                confidence: value.confidence,
                date: self.priced_on?,
                own: false,
            }),
            (None, None) => None,
        }
    }

    /// Whether its value goes into the values file: as the owner said,
    /// else a range of their own does, and a lookup's does if nothing
    /// about it wants their look first.
    pub fn included(&self) -> bool {
        if self.settled().is_none() {
            return false;
        }
        let unless_said = match (&self.state, self.review.range) {
            (_, Some(_)) => true,
            (State::Priced(value), None) => value.accepted,
            _ => false,
        };
        self.review.include.unwrap_or(unless_said)
    }
}

/// One copy's value: its lookup's range and what its signatures add.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopyValue<'a> {
    /// The place of the copy's lookup in the run.
    pub group: usize,
    pub copy: &'a RunCopy,
    pub facts: &'a Facts,
    pub tier: Tier,
    /// The range before any signature.
    pub unsigned: Settled,
    pub premium: Premium,
    pub low_cents: i64,
    pub high_cents: i64,
    /// No higher than medium where a premium is part of the value: what
    /// a signature adds is known less well than what a book sells for.
    pub confidence: Confidence,
    /// Whether the value goes into the values file. A copy signed by
    /// someone the table has no entry for waits until it has, as its
    /// value would be written short of what the signature adds.
    pub included: bool,
}

impl CopyValue<'_> {
    /// The signers whose entries the copy waits for.
    pub fn waits_for(&self) -> impl Iterator<Item = &str> {
        self.premium.missing()
    }
}

/// Every copy of the run that has a value, in the run's order.
pub fn copy_values<'a>(run: &'a ValueRun, table: &SignerTable) -> Vec<CopyValue<'a>> {
    let mut values = Vec::new();
    for (index, group) in run.groups.iter().enumerate() {
        let Some(unsigned) = group.settled() else {
            continue;
        };
        let included = group.included();
        for copy in &group.copies {
            let premium = if copy.signed_as_sold {
                Premium::default()
            } else {
                premium(
                    &copy.signatures,
                    group.facts.grade_type,
                    (unsigned.low_cents, unsigned.high_cents),
                    table,
                )
            };
            let confidence = if premium.high > 0 {
                unsigned.confidence.min(Confidence::Medium)
            } else {
                unsigned.confidence
            };
            values.push(CopyValue {
                group: index,
                copy,
                facts: &group.facts,
                tier: group.tier,
                unsigned,
                low_cents: unsigned
                    .low_cents
                    .saturating_add(premium.low)
                    .min(MAX_CENTS),
                high_cents: unsigned
                    .high_cents
                    .saturating_add(premium.high)
                    .min(MAX_CENTS),
                confidence,
                included: included && premium.missing().next().is_none(),
                premium,
            });
        }
    }
    values
}

/// Writes the values file for the run's included copies and returns how
/// many it holds.
pub fn write_values(
    run: &ValueRun,
    table: &SignerTable,
    out: impl Write,
) -> Result<usize, ValuesFileError> {
    let values = copy_values(run, table);
    let rows: Vec<ValueRow<'_>> = values
        .iter()
        .filter(|value| value.included)
        .map(|value| ValueRow {
            copy_id: value.copy.copy_id,
            date: value.unsigned.date,
            low_cents: value.low_cents,
            high_cents: value.high_cents,
            basis: value.unsigned.basis,
            series: &value.facts.series,
            number: &value.facts.number,
            variant: &value.facts.variant,
            grade: value.facts.grade,
            grade_type: value.facts.grade_type,
        })
        .collect();
    write_values_file(&rows, out)?;
    Ok(rows.len())
}

/// The signers of the run's copies whose signatures something verifies,
/// each with how many copies they signed, most first. These are the
/// signers a premium depends on.
pub fn signers_of(run: &ValueRun) -> Vec<(String, usize)> {
    let fold = |name: &str| {
        name.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    let mut signers: Vec<(String, String, usize)> = Vec::new();
    for copy in run.groups.iter().flat_map(|group| &group.copies) {
        let mut on_copy: Vec<String> = Vec::new();
        for signature in &copy.signatures {
            let folded = fold(&signature.name);
            if signature.verification == crate::model::Verification::Unverified
                || folded.is_empty()
                || on_copy.contains(&folded)
            {
                continue;
            }
            match signers.iter_mut().find(|(known, ..)| *known == folded) {
                Some((.., count)) => *count += 1,
                None => signers.push((folded.clone(), signature.name.clone(), 1)),
            }
            on_copy.push(folded);
        }
    }
    signers.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    signers
        .into_iter()
        .map(|(_, name, count)| (name, count))
        .collect()
}

/// The columns of the detail file.
pub const DETAIL_COLUMNS: [&str; 33] = [
    "Copy ID",
    "Line",
    "Series",
    "Start Year",
    "Volume",
    "Issue Number",
    "Variant",
    "Printing",
    "Grade",
    "Grade Type",
    "Tier",
    "Status",
    "In Values File",
    "Date",
    "Value",
    "Range Low",
    "Range High",
    "Unsigned Low",
    "Unsigned High",
    "Premium Low",
    "Premium High",
    "Signatures",
    "Basis",
    "Confidence",
    "Newest Sale",
    "Edition Priced",
    "Note",
    "Question",
    "Answer",
    "Record Difference",
    "Flags",
    "Signed Sales",
    "Sources",
];

fn confidence_word(confidence: Confidence) -> &'static str {
    match confidence {
        Confidence::High => "high",
        Confidence::Medium => "medium",
        Confidence::Low => "low",
    }
}

/// What a copy's signatures add, in words.
fn signatures_text(copy: &RunCopy, premium: Option<&Premium>) -> String {
    if copy.signatures.is_empty() {
        return String::new();
    }
    if copy.signed_as_sold {
        return "Priced as the signed edition; no separate signature premium.".into();
    }
    let Some(premium) = premium else {
        return copy
            .signatures
            .iter()
            .map(|signature| signature.name.clone())
            .collect::<Vec<_>>()
            .join("; ");
    };
    premium
        .parts
        .iter()
        .map(|part| {
            let kind = match part.kind {
                PremiumKind::OnSlab => "verified on the slab",
                PremiumKind::Certificate => "certificate",
                PremiumKind::Witnessed => "witnessed",
                PremiumKind::Unverified => "unverified, adds nothing",
                PremiumKind::NoEntry => "no premium known yet",
            };
            let sketch = if part.sketch { ", with a sketch" } else { "" };
            match part.kind {
                PremiumKind::Unverified | PremiumKind::NoEntry => {
                    format!("{}: {kind}{sketch}", part.name)
                }
                _ => format!(
                    "{}: {kind}{sketch}, {}-{}",
                    part.name,
                    dollars(part.low),
                    dollars(part.high)
                ),
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Writes the detail file: a row for every copy of the run, priced or
/// not, with its range, what the range rests on, the pages it was read
/// from, and what the owner was asked and answered.
pub fn write_detail(run: &ValueRun, table: &SignerTable, out: impl Write) -> std::io::Result<()> {
    let csv_error = |e: csv::Error| std::io::Error::other(e);
    let mut csv = csv::WriterBuilder::new()
        .terminator(csv::Terminator::CRLF)
        .from_writer(out);
    csv.write_record(DETAIL_COLUMNS).map_err(csv_error)?;
    let values = copy_values(run, table);
    let mut values = values.iter().peekable();
    let shown = |value: Option<String>| value.unwrap_or_default();
    for (index, group) in run.groups.iter().enumerate() {
        let found = match &group.state {
            State::Priced(value) => Some(value.as_ref()),
            _ => None,
        };
        let status = match (&group.state, group.review.range) {
            (State::Priced(_), Some(_)) => "priced; the range is yours".to_owned(),
            (State::Priced(_), None) => "priced".to_owned(),
            (State::NotPriced { why, .. }, own) => format!(
                "{}no price found: {why}",
                if own.is_some() { "your range; " } else { "" }
            ),
            (State::Failed(why), own) => format!(
                "{}the lookup failed: {why}",
                if own.is_some() { "your range; " } else { "" }
            ),
            (State::Pending, Some(_)) => "your range; not yet looked up".to_owned(),
            (State::Pending, None) => "not yet looked up".to_owned(),
        };
        let facts = &group.facts;
        let text = |get: fn(&super::lookup::Valuation) -> &str| {
            found.map(get).unwrap_or_default().to_owned()
        };
        for copy in &group.copies {
            let value = values.next_if(|value| value.group == index);
            let money = |cents: Option<i64>| shown(cents.map(cents_string));
            let in_file = match value {
                Some(value) if value.included => "yes".to_owned(),
                Some(value) => match value.waits_for().collect::<Vec<_>>() {
                    waits if waits.is_empty() => "no".to_owned(),
                    waits => format!("no: no premium known yet for {}", waits.join(", ")),
                },
                None => "no".to_owned(),
            };
            let cells = [
                copy.copy_id.to_string(),
                copy.line.to_string(),
                facts.series.clone(),
                shown(facts.start_year.map(|year| year.to_string())),
                shown(facts.volume.map(|volume| volume.to_string())),
                facts.number.clone(),
                facts.variant.clone(),
                shown(facts.printing.map(|printing| printing.to_string())),
                shown(facts.grade.map(|grade| grade.to_string())),
                facts.grade_type.map_or("", |kind| kind.code()).to_owned(),
                match group.tier {
                    Tier::A => "A",
                    Tier::B => "B",
                    Tier::C => "C",
                }
                .to_owned(),
                status.clone(),
                in_file,
                shown(value.map(|value| value.unsigned.date.to_string())),
                money(value.map(|value| value.high_cents)),
                money(value.map(|value| value.low_cents)),
                money(value.map(|value| value.high_cents)),
                money(value.map(|value| value.unsigned.low_cents)),
                money(value.map(|value| value.unsigned.high_cents)),
                money(value.map(|value| value.premium.low)),
                money(value.map(|value| value.premium.high)),
                signatures_text(copy, value.map(|value| &value.premium)),
                value
                    .map_or("", |value| value.unsigned.basis.code())
                    .to_owned(),
                value
                    .map_or("", |value| confidence_word(value.confidence))
                    .to_owned(),
                shown(found.and_then(|value| value.newest_sale.map(|sale| sale.to_string()))),
                text(|value| &value.edition),
                text(|value| &value.note),
                match (&group.review.answered, found) {
                    // A question already answered is shown with its
                    // answer, unless the lookup asked a new one.
                    (_, Some(value)) if !value.question.is_empty() => value.question.clone(),
                    (Some((question, _)), _) => question.clone(),
                    _ => String::new(),
                },
                group
                    .review
                    .answered
                    .as_ref()
                    .map(|(_, answer)| answer.clone())
                    .unwrap_or_default(),
                text(|value| &value.difference),
                found.map_or_else(String::new, |value| value.flags.join(" | ")),
                text(|value| &value.signed_sales),
                found.map_or_else(String::new, |value| {
                    value
                        .used
                        .iter()
                        .filter_map(|at| value.sources.get(*at))
                        .map(|source| source.url.as_str())
                        .collect::<Vec<_>>()
                        .join(" | ")
                }),
            ];
            csv.write_record(cells.into_iter().map(guarded))
                .map_err(csv_error)?;
        }
    }
    csv.flush()
}
