//! A book as it goes into the export: every field MyLongboxDB keeps for a
//! series, an issue, and an edition, each already checked by the rules
//! MyLongboxDB's import applies, and the copy's grade. Other copy-level
//! fields, such as price paid and storage box, are the owner's to add in
//! MyLongboxDB and are not here.

use std::fmt;

use crate::codes::{Barcode, Isbn};
use crate::collects::CollectsEntry;
use crate::date::{CoverDate, Date, PartialDate};
use crate::issue_number::IssueNumber;

macro_rules! code_enum {
    ($(#[$meta:meta])* pub enum $name:ident {
        $($(#[$vmeta:meta])* $variant:ident = $code:literal,)+
    }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum $name {
            $($(#[$vmeta])* $variant,)+
        }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant,)+];

            /// The code MyLongboxDB writes and reads in its CSV.
            pub const fn code(self) -> &'static str {
                match self {
                    $(Self::$variant => $code,)+
                }
            }

            pub fn from_code(code: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|v| v.code() == code)
            }
        }
    };
}

code_enum! {
    /// What kind of publication a series is.
    pub enum Category {
        Comic = "comic",
        Magazine = "magazine",
        CollectedEdition = "collected",
    }
}

code_enum! {
    pub enum MagazineFormat {
        Standard = "standard",
        Treasury = "treasury",
        Digest = "digest",
    }
}

code_enum! {
    pub enum Distribution {
        Direct = "direct",
        Newsstand = "newsstand",
    }
}

code_enum! {
    pub enum Binding {
        Hardcover = "hardcover",
        Softcover = "softcover",
        OversizedHardcover = "oversized_hardcover",
    }
}

code_enum! {
    /// Who graded a comic or magazine, if anyone.
    pub enum GradeType {
        /// The owner's own estimate.
        Raw = "raw",
        Cgc = "cgc",
        Cbcs = "cbcs",
        Pgx = "pgx",
    }
}

impl GradeType {
    /// Whether a grading company graded it, and so gave it a certificate
    /// number.
    pub fn is_company(self) -> bool {
        self != Self::Raw
    }
}

code_enum! {
    /// How a signature on a copy is known to be real, as MyLongboxDB
    /// records it.
    pub enum Verification {
        Unverified = "unverified",
        /// The owner saw the book signed.
        Witnessed = "witnessed",
        Coa = "coa",
        Jsa = "jsa",
        CgcSignatureSeries = "cgc_ss",
        CgcJsa = "cgc_jsa",
        CbcsWitnessed = "cbcs_witnessed",
        Cbcs = "cbcs",
        Pgx = "pgx",
    }
}

/// A grade from 0.5 to 10.0 in steps of 0.1, held in tenths. Copied from
/// MyLongboxDB's core, whose import reads the same forms.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Grade(u8);

impl Grade {
    pub const MIN: Self = Self(5);
    pub const MAX: Self = Self(100);

    pub fn from_tenths(tenths: u8) -> Option<Self> {
        (Self::MIN.0..=Self::MAX.0)
            .contains(&tenths)
            .then_some(Self(tenths))
    }

    pub fn tenths(self) -> u8 {
        self.0
    }

    /// Reads `9.8`, `9`, or `10.0`. Anything finer than tenths is refused.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let (whole, tenth) = text.split_once('.').unwrap_or((text, "0"));
        if whole.is_empty()
            || whole.len() > 2
            || tenth.len() != 1
            || !whole
                .bytes()
                .chain(tenth.bytes())
                .all(|b| b.is_ascii_digit())
        {
            return None;
        }
        // Two digits can pass for a whole grade, and 26 tenfold already
        // overflows a u8, so the sum is checked rather than assumed small.
        let tenths = whole
            .parse::<u8>()
            .ok()?
            .checked_mul(10)?
            .checked_add(tenth.parse::<u8>().ok()?)?;
        Self::from_tenths(tenths)
    }
}

impl fmt::Display for Grade {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.0 / 10, self.0 % 10)
    }
}

/// The owner's own copy, as far as the Assistant records it: its grade,
/// who graded it, and a grading company's certificate number.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CopyInfo {
    pub grade: Option<Grade>,
    pub grade_type: Option<GradeType>,
    /// Empty unless a grading company graded it.
    pub cert_number: String,
}

code_enum! {
    /// What a creator did on an issue, in the order MyLongboxDB lists
    /// credits.
    pub enum Role {
        Writer = "writer",
        /// Drew the story, when the credit does not say who pencilled
        /// and who inked.
        Artist = "artist",
        Penciller = "penciller",
        Inker = "inker",
        Colorist = "colorist",
        Letterer = "letterer",
        CoverArtist = "cover_artist",
        Editor = "editor",
        /// Magazines: wrote an article.
        Article = "article",
        /// Magazines: gave or conducted an interview.
        Interview = "interview",
    }
}

/// The series a book belongs to. MyLongboxDB adds the book to the series
/// of the same name, start year, and volume if there is one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SeriesInfo {
    pub name: String,
    pub start_year: Option<u16>,
    pub volume: Option<u32>,
    /// Empty when not known.
    pub publisher: String,
    /// Such as Vertigo; empty when none.
    pub imprint: String,
    /// How many issues the series ran to, for a finished one.
    pub known_issue_count: Option<u32>,
    /// Magazines only.
    pub magazine_format: Option<MagazineFormat>,
    /// Magazines only.
    pub black_and_white: Option<bool>,
}

/// A creator's credit on an issue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Credit {
    pub name: String,
    pub role: Role,
}

/// A character or team in an issue, and whether it is their first
/// appearance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Appearance {
    pub name: String,
    pub first: bool,
}

/// A story arc an issue is part of, and which part.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArcPart {
    pub name: String,
    pub part: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IssueInfo {
    /// `None` only for a collected edition that stands alone.
    pub number: Option<IssueNumber>,
    /// The number across a title's relaunches.
    pub legacy_number: Option<u32>,
    pub title: String,
    pub cover_date: Option<CoverDate>,
    pub release_date: Option<Date>,
    pub page_count: Option<u32>,
    pub is_key: bool,
    pub key_reason: String,
    pub synopsis: String,
    pub credits: Vec<Credit>,
    pub characters: Vec<Appearance>,
    pub teams: Vec<Appearance>,
    pub story_arcs: Vec<ArcPart>,
    /// Collected editions only: the issues the book reprints.
    pub collects: Vec<CollectsEntry>,
}

/// The printed version of an issue the owner has: its cover variant,
/// printing, and distribution, and what is printed on it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EditionInfo {
    /// Such as `Cover B`; empty for the standard cover.
    pub variant: String,
    pub printing: Option<u32>,
    pub distribution: Option<Distribution>,
    /// When this edition came out, for one published after the issue
    /// first was.
    pub published: Option<PartialDate>,
    /// The US price printed on the cover, in cents. MyLongboxDB takes
    /// cover prices in US dollars only.
    pub cover_price_cents: Option<i64>,
    /// The Canadian price printed beside it, in Canadian cents.
    pub canadian_cover_price_cents: Option<i64>,
    pub barcode: Option<Barcode>,
    pub isbn: Option<Isbn>,
    pub binding: Option<Binding>,
    /// Who drew this edition's cover, when it differs from the issue's.
    pub cover_artists: Vec<String>,
}

/// A JPEG made from a photo's pixels alone, ready to go into the export.
#[derive(Clone, PartialEq, Eq)]
pub struct Jpeg(Vec<u8>);

impl Jpeg {
    /// The bytes, if they start as a JPEG does; MyLongboxDB checks the
    /// photos it imports the same way before decoding them.
    pub fn new(bytes: Vec<u8>) -> Option<Self> {
        bytes
            .starts_with(&[0xFF, 0xD8, 0xFF])
            .then_some(Self(bytes))
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for Jpeg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Jpeg({} bytes)", self.0.len())
    }
}

/// One book the owner has, as it goes into the export.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Book {
    pub category: Category,
    pub series: SeriesInfo,
    pub issue: IssueInfo,
    pub edition: EditionInfo,
    pub copy: CopyInfo,
    pub front: Option<Jpeg>,
    pub back: Option<Jpeg>,
}

impl Book {
    pub fn new(category: Category, series_name: impl Into<String>) -> Self {
        Self {
            category,
            series: SeriesInfo {
                name: series_name.into(),
                ..SeriesInfo::default()
            },
            issue: IssueInfo::default(),
            edition: EditionInfo::default(),
            copy: CopyInfo::default(),
            front: None,
            back: None,
        }
    }

    /// What MyLongboxDB's import would refuse in this book, each as a
    /// sentence for the owner; empty when it would import.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        let mut problem = |text: &str| problems.push(text.to_owned());
        if self.series.name.split_whitespace().next().is_none() {
            problem("every book needs a series");
        }
        if self
            .series
            .start_year
            .is_some_and(|y| !(1..=9999).contains(&y))
        {
            problem("a series' start year must be between 1 and 9999");
        }
        if self.series.volume == Some(0) {
            problem("volumes are numbered from 1");
        }
        if self.category != Category::Magazine
            && (self.series.magazine_format.is_some() || self.series.black_and_white.is_some())
        {
            problem("only magazines have a magazine format or black-and-white pages");
        }
        // MyLongboxDB's import takes a leading `#` off, so `#` alone is no
        // number at all.
        let numbered = self
            .issue
            .number
            .as_ref()
            .is_some_and(|n| !n.as_str().trim_start_matches('#').trim().is_empty());
        if self.issue.number.is_some() && !numbered {
            problem("an issue number needs more than `#`");
        } else if !numbered && self.category != Category::CollectedEdition {
            problem("comics and magazines need an issue number");
        }
        if !self.issue.collects.is_empty() && self.category != Category::CollectedEdition {
            problem("only collected editions list the issues they reprint");
        }
        if self.issue.story_arcs.iter().any(|a| a.part == Some(0)) {
            problem("story arc parts are numbered from 1");
        }
        if self.edition.printing == Some(0) {
            problem("printings are numbered from 1");
        }
        if self.edition.cover_price_cents.is_some_and(|c| c < 0)
            || self
                .edition
                .canadian_cover_price_cents
                .is_some_and(|c| c < 0)
        {
            problem("prices cannot be negative");
        }
        let names = self.issue.credits.iter().map(|c| c.name.as_str()).chain(
            self.issue
                .characters
                .iter()
                .chain(&self.issue.teams)
                .map(|a| a.name.as_str()),
        );
        let names = names
            .chain(self.issue.story_arcs.iter().map(|a| a.name.as_str()))
            .chain(self.edition.cover_artists.iter().map(String::as_str));
        let names: Vec<&str> = names.collect();
        if names.iter().any(|n| n.trim().is_empty()) {
            problem("a name in a list is blank");
        }
        // MyLongboxDB would keep it as one name holding the mark, which
        // its search then finds beside each real one; the export never
        // hides a separator inside a name.
        if names.iter().any(|n| n.contains([';', '|'])) {
            problem("a name in a list holds a ; or |, which separate names");
        }
        if self.category == Category::CollectedEdition
            && (self.copy.grade.is_some() || self.copy.grade_type.is_some())
        {
            problem("collected editions have a condition, not a grade");
        }
        problems
    }
}

/// How sure the model was of a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Confidence {
    Low,
    Medium,
    High,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn comic() -> Book {
        let mut book = Book::new(Category::Comic, "Amazing Spider-Man");
        book.issue.number = Some(IssueNumber::new("300").unwrap());
        book
    }

    #[test]
    fn codes_match_mylongboxdb() {
        assert_eq!(Category::CollectedEdition.code(), "collected");
        assert_eq!(Role::CoverArtist.code(), "cover_artist");
        assert_eq!(
            Binding::from_code("oversized_hardcover"),
            Some(Binding::OversizedHardcover)
        );
        assert_eq!(Distribution::from_code("Direct"), None);
    }

    #[test]
    fn a_plain_comic_has_no_problems() {
        assert!(comic().problems().is_empty());
    }

    #[test]
    fn what_mylongboxdb_refuses_is_reported() {
        type Change = fn(&mut Book);
        let cases: [(&str, Change); 10] = [
            ("series", |b| b.series.name = "  ".into()),
            ("start year", |b| b.series.start_year = Some(0)),
            ("volume", |b| b.series.volume = Some(0)),
            ("magazine", |b| b.series.black_and_white = Some(true)),
            ("issue number", |b| b.issue.number = None),
            ("more than", |b| {
                b.issue.number = Some(IssueNumber::new(" # ").unwrap())
            }),
            ("reprint", |b| {
                b.issue.collects = crate::collects::parse_collects("Thor (1966) 337").unwrap();
            }),
            ("part", |b| {
                b.issue.story_arcs.push(ArcPart {
                    name: "Kraven's Last Hunt".into(),
                    part: Some(0),
                });
            }),
            ("printing", |b| b.edition.printing = Some(0)),
            ("blank", |b| b.edition.cover_artists.push(" ".into())),
        ];
        for (word, change) in cases {
            let mut book = comic();
            change(&mut book);
            let problems = book.problems();
            assert_eq!(problems.len(), 1, "{word}: {problems:?}");
            assert!(problems[0].contains(word), "{word}: {problems:?}");
        }
    }

    #[test]
    fn a_name_holding_a_separator_is_refused() {
        for name in ["Jack Kirby; John Romita", "Hulk | Thing"] {
            let mut book = comic();
            book.edition.cover_artists.push(name.into());
            let problems = book.problems();
            assert_eq!(problems.len(), 1, "{name}: {problems:?}");
            assert!(problems[0].contains("separate names"), "{problems:?}");
        }
        let mut book = comic();
        book.issue.characters.push(Appearance {
            name: "Cloak; Dagger".into(),
            first: true,
        });
        assert_eq!(book.problems().len(), 1);
    }

    #[test]
    fn grades_read_as_mylongboxdb_reads_them() {
        assert_eq!(Grade::parse("9.8").map(Grade::tenths), Some(98));
        assert_eq!(Grade::parse("9").map(Grade::tenths), Some(90));
        assert_eq!(Grade::parse("10").map(Grade::tenths), Some(100));
        assert_eq!(Grade::parse("0.5").map(Grade::tenths), Some(5));
        for bad in [
            "0", "0.0", "0.4", "10.1", "9.85", "9.", ".5", "-1", "nm", "", "100", "11", "26",
            "25.6", "99.9",
        ] {
            assert_eq!(Grade::parse(bad), None, "{bad}");
        }
        assert_eq!(Grade::parse("9").unwrap().to_string(), "9.0");
        assert_eq!(Grade::MAX.to_string(), "10.0");
        assert_eq!(GradeType::from_code("cbcs"), Some(GradeType::Cbcs));
        assert!(!GradeType::Raw.is_company());
    }

    #[test]
    fn a_collected_edition_has_no_grade() {
        let mut book = Book::new(Category::CollectedEdition, "Watchmen");
        book.copy.grade = Grade::parse("9.8");
        assert_eq!(book.problems().len(), 1);
    }

    #[test]
    fn a_collected_edition_may_stand_alone() {
        let mut book = Book::new(Category::CollectedEdition, "Watchmen");
        book.issue.collects = crate::collects::parse_collects("Watchmen (1986) 1-12").unwrap();
        assert!(book.problems().is_empty());
    }

    #[test]
    fn jpegs_are_recognised_by_their_start() {
        assert!(Jpeg::new(vec![0xFF, 0xD8, 0xFF, 0xE0]).is_some());
        assert!(Jpeg::new(b"\x89PNG".to_vec()).is_none());
        assert_eq!(
            format!("{:?}", Jpeg::new(vec![0xFF, 0xD8, 0xFF]).unwrap()),
            "Jpeg(3 bytes)"
        );
    }
}
