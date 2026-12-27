//! The values file: a CSV naming copies by their ids, each row a dated
//! value, which MyLongboxDB reads to add an entry to each copy's value
//! history.
//!
//! MyLongboxDB keeps one amount for an entry and a line of text saying
//! where it came from. The amount written is the high end of a copy's
//! range, and the text says what the range is and what it rests on.

use std::fmt;
use std::io::Write;

use uuid::Uuid;

use crate::date::Date;
use crate::export::FORMULA_STARTS;
use crate::model::{Grade, GradeType};
use crate::money::cents_string;

use super::collection::OwnedCopy;

/// The longest source MyLongboxDB takes, in characters.
pub const MAX_SOURCE: usize = 500;

/// The columns written. MyLongboxDB reads the first five by name and
/// passes over the rest, which say which book a row is to someone
/// reading the file.
pub const VALUE_COLUMNS: [&str; 10] = [
    "Copy ID",
    "Date",
    "Value",
    "Currency",
    "Source",
    "Series",
    "Issue Number",
    "Variant",
    "Grade",
    "Grade Type",
];

/// What a range rests on, strongest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Basis {
    /// Completed sales of this edition at this grade.
    Sold,
    /// Completed sales of this edition whose listings state no grade,
    /// as most sales of raw copies are.
    SoldUngraded,
    /// Completed sales, read across from nearby grades or from another
    /// edition of the issue.
    Interpolated,
    /// Only what dealers ask, which is more than books sell for.
    Asking,
    /// No sales or listings; judged from comparable books.
    Estimate,
}

impl Basis {
    pub const ALL: [Self; 5] = [
        Self::Sold,
        Self::SoldUngraded,
        Self::Interpolated,
        Self::Asking,
        Self::Estimate,
    ];

    pub const fn code(self) -> &'static str {
        match self {
            Self::Sold => "sold",
            Self::SoldUngraded => "sold_ungraded",
            Self::Interpolated => "interpolated",
            Self::Asking => "asking",
            Self::Estimate => "estimate",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|basis| basis.code() == code)
    }

    /// Whether the range rests on completed sales of the issue.
    pub const fn is_sales(self) -> bool {
        matches!(self, Self::Sold | Self::SoldUngraded | Self::Interpolated)
    }

    /// The basis as a value's source names it.
    const fn words(self) -> &'static str {
        match self {
            Self::Sold => "Sold listings",
            Self::SoldUngraded => "Sold listings, grade not stated",
            Self::Interpolated => "Sold listings at nearby grades",
            Self::Asking => "Asking prices",
            Self::Estimate => "Estimate, no sales found",
        }
    }
}

/// Cents as dollars the way a person writes them: `$1,250`, or
/// `$1,250.50` when there are cents.
pub fn dollars(cents: i64) -> String {
    let cents = cents.max(0);
    let digits = (cents / 100).to_string();
    let mut whole = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            whole.push(',');
        }
        whole.push(digit);
    }
    match cents % 100 {
        0 => format!("${whole}"),
        rest => format!("${whole}.{rest:02}"),
    }
}

/// What a value's source says: what the range rests on, and the range
/// the stated value is the high end of.
pub fn source(basis: Basis, low_cents: i64, high_cents: i64) -> String {
    format!(
        "{}, high end of range {}-{}",
        basis.words(),
        dollars(low_cents),
        dollars(high_cents)
    )
}

/// One copy's value to write.
#[derive(Clone, Copy, Debug)]
pub struct ValueRow<'a> {
    pub copy_id: Uuid,
    /// The day the value was researched.
    pub date: Date,
    pub low_cents: i64,
    pub high_cents: i64,
    pub basis: Basis,
    /// Which book the row is, for someone reading the file.
    pub series: &'a str,
    pub number: &'a str,
    pub variant: &'a str,
    pub grade: Option<Grade>,
    pub grade_type: Option<GradeType>,
}

impl<'a> ValueRow<'a> {
    pub fn of(copy: &'a OwnedCopy, date: Date, range: (i64, i64), basis: Basis) -> Self {
        Self {
            copy_id: copy.copy_id,
            date,
            low_cents: range.0,
            high_cents: range.1,
            basis,
            series: &copy.series,
            number: &copy.number,
            variant: &copy.variant,
            grade: copy.grade,
            grade_type: copy.grade_type,
        }
    }
}

/// Why a values file could not be written.
#[derive(Debug)]
pub enum ValuesFileError {
    /// The row at this place has a range that is below nothing or whose
    /// low end is above its high end.
    BadRange(usize),
    /// Two rows are for one copy on one day.
    Repeated(usize),
    Io(std::io::Error),
}

impl fmt::Display for ValuesFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadRange(row) => write!(f, "value {} has a range that cannot be", row + 1),
            Self::Repeated(row) => write!(f, "value {} repeats an earlier one", row + 1),
            Self::Io(e) => write!(f, "the values file could not be written: {e}"),
        }
    }
}

impl std::error::Error for ValuesFileError {}

impl From<std::io::Error> for ValuesFileError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

/// A cell a spreadsheet would read as a formula, written after a `'`,
/// which MyLongboxDB takes off again. A series or variant name comes
/// from a collection file, which may have been made anywhere.
pub(super) fn guarded(cell: String) -> String {
    if cell.starts_with(FORMULA_STARTS) {
        format!("'{cell}")
    } else {
        cell
    }
}

/// Writes `rows` as a values file. Nothing is written unless every row
/// can be.
pub fn write_values_file(rows: &[ValueRow<'_>], out: impl Write) -> Result<(), ValuesFileError> {
    let mut seen = std::collections::HashSet::new();
    for (n, row) in rows.iter().enumerate() {
        if row.low_cents < 0 || row.low_cents > row.high_cents {
            return Err(ValuesFileError::BadRange(n));
        }
        if !seen.insert((row.copy_id, row.date)) {
            return Err(ValuesFileError::Repeated(n));
        }
    }
    let csv_error = |e: csv::Error| ValuesFileError::Io(std::io::Error::other(e));
    let mut csv = csv::WriterBuilder::new()
        .terminator(csv::Terminator::CRLF)
        .from_writer(out);
    csv.write_record(VALUE_COLUMNS).map_err(csv_error)?;
    for row in rows {
        let cells = [
            row.copy_id.to_string(),
            row.date.to_string(),
            cents_string(row.high_cents),
            "USD".to_owned(),
            source(row.basis, row.low_cents, row.high_cents),
            row.series.to_owned(),
            row.number.to_owned(),
            row.variant.to_owned(),
            row.grade.map(|g| g.to_string()).unwrap_or_default(),
            row.grade_type.map_or("", |t| t.code()).to_owned(),
        ];
        csv.write_record(cells.into_iter().map(guarded))
            .map_err(csv_error)?;
    }
    csv.flush()?;
    Ok(())
}
