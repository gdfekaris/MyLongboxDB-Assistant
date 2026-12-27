//! A MyLongboxDB full export, read to value its copies.
//!
//! The archive is a file from anywhere, so it is read within limits,
//! every cell is checked, and a row that cannot be used is reported, not
//! fatal. Only the columns valuing needs are kept: what a copy cost, who
//! sold it, where it is stored, its tags, its notes, and its certificate
//! numbers are never taken out of the file.

use std::collections::HashSet;
use std::fmt;
use std::io::{Read, Seek};

use uuid::Uuid;

use crate::date::{CoverDate, Date, PartialDate};
use crate::export::FORMULA_STARTS;
use crate::lookup::clean;
use crate::model::{Binding, Category, Distribution, Grade, GradeType, Verification};
use crate::money::parse_cents;

/// The largest `collection.csv` read, the same limit MyLongboxDB's
/// import sets.
pub const MAX_CSV_BYTES: u64 = 100 * 1024 * 1024;

/// The longest name kept, in characters: a series, a publisher, a
/// variant, a signer.
const MAX_NAME: usize = 200;
/// The longest free text kept: why a book is a key, where a value came
/// from.
const MAX_TEXT: usize = 500;
/// The most signatures and recorded values kept for one copy.
const MAX_SIGNATURES: usize = 50;
const MAX_VALUES: usize = 1_000;

/// Conditions of a collected edition as MyLongboxDB writes them, best
/// to worst.
pub const BOOK_CONDITIONS: [&str; 7] = [
    "sealed",
    "new",
    "like_new",
    "very_good",
    "good",
    "fair",
    "poor",
];

/// Page qualities as MyLongboxDB writes them, best to worst.
pub const PAGE_QUALITIES: [&str; 17] = [
    "white",
    "off_white_to_white",
    "off_white",
    "cream_to_off_white",
    "cream",
    "light_tan_to_off_white",
    "light_tan_to_cream",
    "light_tan",
    "tan_to_off_white",
    "tan_to_cream",
    "tan",
    "dark_tan_to_off_white",
    "dark_tan",
    "brown_to_off_white",
    "brown_to_tan",
    "brown",
    "brown_brittle",
];

/// Why a file could not be read at all.
#[derive(Debug)]
pub enum CollectionError {
    /// Not a zip archive holding a `collection.csv`.
    NotAnExport,
    TooLarge,
    /// The CSV is not UTF-8 text in rows and columns.
    Unreadable,
    /// A column every row needs is missing from the header.
    MissingColumn(&'static str),
    Io(std::io::Error),
}

impl fmt::Display for CollectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAnExport => f.write_str("the file is not a MyLongboxDB full export"),
            Self::TooLarge => f.write_str("the export's collection.csv is too large to read"),
            Self::Unreadable => f.write_str("the export's collection.csv cannot be read"),
            Self::MissingColumn(name) => {
                write!(f, "the export's collection.csv has no {name} column")
            }
            Self::Io(e) => write!(f, "the file could not be read: {e}"),
        }
    }
}

impl std::error::Error for CollectionError {}

impl From<std::io::Error> for CollectionError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

/// What was wrong with a row, or with one of its cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowProblem {
    /// The row is left out: it has no Copy ID, or one that cannot be read.
    NoCopyId,
    /// The row is left out: an earlier row has the same Copy ID.
    RepeatedCopyId,
    /// The row is left out: it names no series.
    NoSeries,
    /// The copy is kept, without what this column held.
    Unread(&'static str),
}

impl RowProblem {
    /// Whether the row's copy was left out of the collection.
    pub fn left_out(self) -> bool {
        !matches!(self, Self::Unread(_))
    }
}

/// A problem and the line of `collection.csv` it is on, counting the
/// header as line 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowNote {
    pub line: u64,
    pub problem: RowProblem,
}

/// A signature on a copy, as far as a premium depends on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signature {
    pub name: String,
    pub verification: Verification,
    /// Whether the signer also drew a sketch.
    pub sketch: bool,
}

/// A value the collection already records for a copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedValue {
    pub date: Date,
    /// The amount as written, in `currency`.
    pub amount: String,
    pub currency: String,
    pub source: String,
}

impl RecordedValue {
    /// The amount in cents, when it is in US dollars.
    pub fn usd_cents(&self) -> Option<i64> {
        (self.currency == "USD")
            .then(|| parse_cents(&self.amount).ok())
            .flatten()
    }
}

/// One physical copy from the export.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnedCopy {
    pub copy_id: Uuid,
    /// The row's line in `collection.csv`.
    pub line: u64,
    pub series: String,
    pub start_year: Option<u16>,
    pub volume: Option<u32>,
    pub publisher: String,
    pub category: Option<Category>,
    /// Empty for a book with no number.
    pub number: String,
    pub cover_date: Option<CoverDate>,
    pub variant: String,
    pub printing: Option<u32>,
    pub distribution: Option<Distribution>,
    /// When this edition came out, where that is later than the issue:
    /// a facsimile or a reprint.
    pub published: Option<PartialDate>,
    pub binding: Option<Binding>,
    pub grade: Option<Grade>,
    pub grade_type: Option<GradeType>,
    /// What kind of label a slab carries, in the owner's words.
    pub label: String,
    /// The noted collection the copy once belonged to, if any.
    pub pedigree: String,
    /// One of [`PAGE_QUALITIES`].
    pub page_quality: Option<&'static str>,
    /// One of [`BOOK_CONDITIONS`]: how a collected edition is recorded,
    /// in place of a grade.
    pub book_condition: Option<&'static str>,
    pub key: bool,
    pub key_reason: String,
    pub signatures: Vec<Signature>,
    /// Oldest first, as the export lists them.
    pub values: Vec<RecordedValue>,
}

impl OwnedCopy {
    /// Whether a grading company sealed the copy in a slab.
    pub fn is_slab(&self) -> bool {
        self.grade_type.is_some_and(GradeType::is_company)
    }

    /// The date of the newest value the collection records for the copy.
    pub fn newest_value(&self) -> Option<Date> {
        self.values.iter().map(|v| v.date).max()
    }

    /// Whether the collection records a value dated `date` or later, so
    /// a run may leave the copy alone.
    pub fn valued_since(&self, date: Date) -> bool {
        self.newest_value().is_some_and(|newest| newest >= date)
    }
}

/// The copies of an export and what was wrong with its rows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Collection {
    pub copies: Vec<OwnedCopy>,
    pub notes: Vec<RowNote>,
}

/// A cell as it was before export guarded it against being read as a
/// formula, as MyLongboxDB's import takes the guard off.
fn unguarded(cell: &str) -> &str {
    match cell.strip_prefix('\'') {
        Some(rest) if rest.starts_with(FORMULA_STARTS) => rest.trim(),
        _ => cell,
    }
}

/// A list cell split at each `separator` a backslash does not keep,
/// with the backslashes left in so each item's parts can be split after.
fn split_items(text: &str, separator: char) -> Vec<String> {
    let mut items = vec![String::new()];
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        let item = items.last_mut().expect("never empty");
        if c == '\\' {
            item.push(c);
            item.extend(chars.next());
        } else if c == separator {
            items.push(String::new());
        } else {
            item.push(c);
        }
    }
    items
        .into_iter()
        .filter(|item| !item.trim().is_empty())
        .collect()
}

/// An item's parts, known by their place, so empty ones are kept.
fn split_parts(item: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut chars = item.chars();
    while let Some(c) = chars.next() {
        let part = parts.last_mut().expect("never empty");
        if c == '\\' {
            part.extend(chars.next());
        } else if c == '|' {
            parts.push(String::new());
        } else {
            part.push(c);
        }
    }
    parts.iter().map(|p| p.trim().to_owned()).collect()
}

/// The columns read, by where each is in a row.
struct Columns {
    at: Vec<Option<usize>>,
}

/// The columns kept. Every other column of the export is passed over.
const READ: [&str; 23] = [
    "Copy ID",
    "Series",
    "Start Year",
    "Volume",
    "Publisher",
    "Category",
    "Issue Number",
    "Cover Date",
    "Variant",
    "Printing",
    "Distribution",
    "Published",
    "Binding",
    "Grade",
    "Grade Type",
    "Label",
    "Pedigree",
    "Page Quality",
    "Book Condition",
    "Key Issue",
    "Key Reason",
    "Signatures",
    "Value History",
];

/// The columns no row can do without.
const NEEDED: [&str; 3] = ["Copy ID", "Series", "Issue Number"];

impl Columns {
    fn find(header: &csv::StringRecord) -> Result<Self, CollectionError> {
        let at: Vec<Option<usize>> = READ
            .iter()
            .map(|name| header.iter().position(|h| h.trim() == *name))
            .collect();
        for needed in NEEDED {
            let place = READ.iter().position(|name| *name == needed);
            if place.and_then(|i| at[i]).is_none() {
                return Err(CollectionError::MissingColumn(needed));
            }
        }
        Ok(Self { at })
    }

    /// A row's cell under the column `name`, without its formula guard.
    fn cell<'r>(&self, row: &'r csv::StringRecord, name: &str) -> &'r str {
        READ.iter()
            .position(|n| *n == name)
            .and_then(|i| self.at[i])
            .and_then(|i| row.get(i))
            .map_or("", |cell| unguarded(cell.trim()))
    }
}

/// A cover date as the export writes it: `YYYY-MM` or `YYYY`.
pub(super) fn cover_date(text: &str) -> Option<CoverDate> {
    let date: PartialDate = text.parse().ok()?;
    if date.date().is_some() {
        return None;
    }
    CoverDate::new(date.year(), date.month())
}

fn signatures(cell: &str, unread: &mut bool) -> Vec<Signature> {
    split_items(cell, ';')
        .iter()
        .take(MAX_SIGNATURES)
        .filter_map(|item| {
            let parts = split_parts(item);
            let part = |i: usize| parts.get(i).map_or("", String::as_str);
            let name = clean(part(0), MAX_NAME);
            if name.is_empty() {
                *unread = true;
                return None;
            }
            // A signature of a kind not known here earns nothing, as an
            // unverified one does.
            let verification = match part(1) {
                "" => Verification::Unverified,
                code => Verification::from_code(code).unwrap_or_else(|| {
                    *unread = true;
                    Verification::Unverified
                }),
            };
            Some(Signature {
                name,
                verification,
                sketch: part(5).eq_ignore_ascii_case("sketch"),
            })
        })
        .collect()
}

fn values(cell: &str, unread: &mut bool) -> Vec<RecordedValue> {
    split_items(cell, ';')
        .iter()
        .take(MAX_VALUES)
        .filter_map(|item| {
            let parts = split_parts(item);
            let part = |i: usize| parts.get(i).map_or("", String::as_str);
            let Ok(date) = part(0).parse::<Date>() else {
                *unread = true;
                return None;
            };
            Some(RecordedValue {
                date,
                amount: clean(part(1), 40),
                currency: clean(part(2), 8),
                source: clean(part(3), MAX_TEXT),
            })
        })
        .collect()
}

/// One row as a copy, with the columns of it that could not be read, or
/// why the row is left out.
fn copy(
    columns: &Columns,
    row: &csv::StringRecord,
    line: u64,
) -> Result<(OwnedCopy, Vec<&'static str>), RowProblem> {
    let cell = |name: &str| columns.cell(row, name);
    let copy_id = Uuid::parse_str(cell("Copy ID")).map_err(|_| RowProblem::NoCopyId)?;
    let series = clean(cell("Series"), MAX_NAME);
    if series.is_empty() {
        return Err(RowProblem::NoSeries);
    }
    let mut unread = Vec::new();
    // A cell that is filled in but not as the export writes it is passed
    // over and named, so the owner can see what the search went without.
    let mut read = |name: &'static str, found: bool| {
        if !found && !cell(name).is_empty() {
            unread.push(name);
        }
    };
    let start_year = cell("Start Year")
        .parse::<u16>()
        .ok()
        .filter(|y| (1..=9999).contains(y));
    read("Start Year", start_year.is_some());
    let volume = cell("Volume").parse::<u32>().ok();
    read("Volume", volume.is_some());
    let cover = cover_date(cell("Cover Date"));
    read("Cover Date", cover.is_some());
    let printing = cell("Printing").parse::<u32>().ok();
    read("Printing", printing.is_some());
    let distribution = Distribution::from_code(cell("Distribution"));
    read("Distribution", distribution.is_some());
    let published = cell("Published").parse::<PartialDate>().ok();
    read("Published", published.is_some());
    let grade = Grade::parse(cell("Grade"));
    read("Grade", grade.is_some());
    let grade_type = GradeType::from_code(cell("Grade Type"));
    read("Grade Type", grade_type.is_some());
    let page_quality = PAGE_QUALITIES
        .iter()
        .copied()
        .find(|q| *q == cell("Page Quality"));
    read("Page Quality", page_quality.is_some());
    let book_condition = BOOK_CONDITIONS
        .iter()
        .copied()
        .find(|c| *c == cell("Book Condition"));
    read("Book Condition", book_condition.is_some());
    let category = Category::from_code(cell("Category"));
    read("Category", category.is_some());
    let binding = Binding::from_code(cell("Binding"));
    read("Binding", binding.is_some());
    let key = match cell("Key Issue") {
        "yes" => Some(true),
        "no" | "" => Some(false),
        _ => None,
    };
    read("Key Issue", key.is_some());
    let mut bad_signature = false;
    let signatures = signatures(cell("Signatures"), &mut bad_signature);
    read("Signatures", !bad_signature);
    let mut bad_value = false;
    let values = values(cell("Value History"), &mut bad_value);
    read("Value History", !bad_value);
    let copy = OwnedCopy {
        copy_id,
        line,
        series,
        start_year,
        volume,
        publisher: clean(cell("Publisher"), MAX_NAME),
        category,
        number: clean(cell("Issue Number"), 64),
        cover_date: cover,
        variant: clean(cell("Variant"), MAX_NAME),
        printing,
        distribution,
        published,
        binding,
        grade,
        grade_type,
        label: clean(cell("Label"), MAX_NAME),
        pedigree: clean(cell("Pedigree"), MAX_NAME),
        page_quality,
        book_condition,
        key: key.unwrap_or(false),
        key_reason: clean(cell("Key Reason"), MAX_TEXT),
        signatures,
        values,
    };
    Ok((copy, unread))
}

/// Reads the text of a `collection.csv`.
pub fn read_csv(bytes: &[u8]) -> Result<Collection, CollectionError> {
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_CSV_BYTES {
        return Err(CollectionError::TooLarge);
    }
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let mut reader = csv::ReaderBuilder::new()
        .flexible(true)
        .has_headers(false)
        .from_reader(bytes);
    let mut rows = reader.records();
    let header = match rows.next() {
        Some(Ok(header)) => header,
        _ => return Err(CollectionError::Unreadable),
    };
    let columns = Columns::find(&header)?;
    let mut collection = Collection::default();
    let mut seen = HashSet::new();
    // Lines are counted here: a row's place in the file is where a
    // person would look for it, and a cell may hold line breaks.
    let (mut counted, mut line) = (0, 1);
    for row in rows {
        let row = row.map_err(|_| CollectionError::Unreadable)?;
        if row.iter().all(|cell| cell.trim().is_empty()) {
            continue;
        }
        let at = row.position().map_or(0, csv::Position::byte);
        let mut start = usize::try_from(at).unwrap_or(usize::MAX).min(bytes.len());
        // A row may be said to start at the end of the line before it.
        while matches!(bytes.get(start), Some(b'\r' | b'\n')) {
            start += 1;
        }
        line += bytes[counted..start]
            .iter()
            .filter(|b| **b == b'\n')
            .count() as u64;
        counted = start;
        let mut note = |problem| collection.notes.push(RowNote { line, problem });
        match copy(&columns, &row, line) {
            Ok((copy, _)) if !seen.insert(copy.copy_id) => note(RowProblem::RepeatedCopyId),
            Ok((copy, unread)) => {
                unread.into_iter().map(RowProblem::Unread).for_each(note);
                collection.copies.push(copy);
            }
            Err(problem) => note(problem),
        }
    }
    Ok(collection)
}

/// Reads a full export: the `collection.csv` inside the archive. The
/// photos in it are left where they are.
pub fn read_export(archive: impl Read + Seek) -> Result<Collection, CollectionError> {
    let mut archive = zip::ZipArchive::new(archive).map_err(|_| CollectionError::NotAnExport)?;
    let entry = archive
        .by_name("collection.csv")
        .map_err(|_| CollectionError::NotAnExport)?;
    if entry.size() > MAX_CSV_BYTES {
        return Err(CollectionError::TooLarge);
    }
    let mut bytes = Vec::new();
    // The size an archive states for a file may be false, so reading
    // stops at the limit whatever it says.
    entry
        .take(MAX_CSV_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| CollectionError::NotAnExport)?;
    read_csv(&bytes)
}
