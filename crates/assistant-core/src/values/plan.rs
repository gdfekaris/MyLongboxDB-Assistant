//! What a run does with a collection before any lookup: what of a copy a
//! request may carry, how much effort a copy is worth, and which copies
//! one lookup can answer for.

use crate::date::{CoverDate, Date, PartialDate};
use crate::model::{Binding, Category, Distribution, Grade, GradeType};

use super::collection::OwnedCopy;

/// Everything about a copy that a price lookup is given, and so all of
/// a collection that leaves the machine. It has no place for a copy's
/// id, what it cost, who sold it, where it is kept, its tags or notes,
/// a certificate number, or who signed it, so a request built from this
/// cannot carry them.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Facts {
    pub series: String,
    pub start_year: Option<u16>,
    pub volume: Option<u32>,
    pub publisher: String,
    pub category: Option<Category>,
    pub number: String,
    pub cover_date: Option<CoverDate>,
    pub variant: String,
    pub printing: Option<u32>,
    pub distribution: Option<Distribution>,
    pub published: Option<PartialDate>,
    pub binding: Option<Binding>,
    pub grade: Option<Grade>,
    pub grade_type: Option<GradeType>,
    pub label: String,
    pub pedigree: String,
    pub page_quality: Option<&'static str>,
    pub book_condition: Option<&'static str>,
    pub key_reason: String,
}

impl Facts {
    pub fn of(copy: &OwnedCopy) -> Self {
        Self {
            series: copy.series.clone(),
            start_year: copy.start_year,
            volume: copy.volume,
            publisher: copy.publisher.clone(),
            category: copy.category,
            number: copy.number.clone(),
            cover_date: copy.cover_date,
            variant: copy.variant.clone(),
            printing: copy.printing,
            distribution: copy.distribution,
            published: copy.published,
            binding: copy.binding,
            grade: copy.grade,
            grade_type: copy.grade_type,
            label: copy.label.clone(),
            pedigree: copy.pedigree.clone(),
            page_quality: copy.page_quality,
            book_condition: copy.book_condition,
            key_reason: copy.key_reason.clone(),
        }
    }
}

/// How much looking a copy is worth, set before any lookup. Most of a
/// collection's value sits in few of its books, and the rest are worth
/// less than a long search for their price would cost.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Tier {
    /// Slabs, signed books, and anything from before 1980.
    A,
    /// Books the owner marked as keys, variants, and the 1980s.
    B,
    /// Common raw books from 1990 on.
    C,
}

impl Tier {
    pub const ALL: [Self; 3] = [Self::A, Self::B, Self::C];
}

/// The year this copy's edition is from: when it came out if that is
/// recorded, as a facsimile is as old as itself and not as the issue it
/// reprints; else its cover date; else the year its series began.
fn year(copy: &OwnedCopy) -> Option<u16> {
    copy.published
        .map(PartialDate::year)
        .or(copy.cover_date.map(CoverDate::year))
        .or(copy.start_year)
}

pub fn tier(copy: &OwnedCopy) -> Tier {
    let year = year(copy);
    if copy.is_slab() || !copy.signatures.is_empty() || year.is_some_and(|y| y < 1980) {
        Tier::A
    } else if copy.key
        || !copy.key_reason.is_empty()
        || !copy.variant.is_empty()
        || year.is_some_and(|y| y < 1990)
    {
        Tier::B
    } else {
        Tier::C
    }
}

/// Copies one lookup answers for: the same edition in the same grade.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub facts: Facts,
    /// The highest tier among its copies.
    pub tier: Tier,
    /// Where each of its copies is in the list the groups were made
    /// from.
    pub copies: Vec<usize>,
}

/// Which copies a run values.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scope {
    /// Leave alone a copy the collection already values on this date or
    /// later.
    pub not_valued_since: Option<Date>,
    /// Only copies of this tier.
    pub tier: Option<Tier>,
    /// Only copies of the series of this name, however it is cased or
    /// spaced.
    pub series: Option<String>,
}

/// A series name as two spellings of it are told to be the same.
fn folded(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

impl Scope {
    pub fn takes(&self, copy: &OwnedCopy) -> bool {
        self.not_valued_since
            .is_none_or(|date| !copy.valued_since(date))
            && self.tier.is_none_or(|wanted| tier(copy) == wanted)
            && self
                .series
                .as_deref()
                .is_none_or(|wanted| folded(wanted) == folded(&copy.series))
    }
}

/// The lookups a run over `copies` needs, in the order their first
/// copies come in the collection. Two copies alike in everything a
/// lookup is told share one, however they differ in what it is not
/// told.
pub fn groups(copies: &[OwnedCopy], scope: &Scope) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    let mut place = std::collections::HashMap::new();
    for (index, copy) in copies.iter().enumerate() {
        if !scope.takes(copy) {
            continue;
        }
        let facts = Facts::of(copy);
        let tier = tier(copy);
        match place.get(&facts) {
            Some(&at) => {
                let group: &mut Group = &mut groups[at];
                group.copies.push(index);
                group.tier = group.tier.min(tier);
            }
            None => {
                place.insert(facts.clone(), groups.len());
                groups.push(Group {
                    facts,
                    tier,
                    copies: vec![index],
                });
            }
        }
    }
    groups
}
