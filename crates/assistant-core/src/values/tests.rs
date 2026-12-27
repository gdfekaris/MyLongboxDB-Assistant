use std::io::{Cursor, Write};

use uuid::Uuid;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

use super::*;
use crate::date::Date;
use crate::export::{COLUMNS, write_export};
use crate::issue_number::IssueNumber;
use crate::model::{Binding, Book, Category, Distribution, Grade, GradeType, Verification};

const ROBOT: &str = "0b7c2a52-3a0e-4f0e-9d1c-6f5a3d2b1c01";
const ROCKET: &str = "0b7c2a52-3a0e-4f0e-9d1c-6f5a3d2b1c02";
const RANGER: &str = "0b7c2a52-3a0e-4f0e-9d1c-6f5a3d2b1c03";

/// A `collection.csv` with every column of an export, each row filled
/// only where it names a column.
fn csv_of(rows: &[&[(&str, &str)]]) -> Vec<u8> {
    let mut csv = csv::WriterBuilder::new()
        .terminator(csv::Terminator::CRLF)
        .from_writer(Vec::new());
    csv.write_record(COLUMNS).unwrap();
    for row in rows {
        for (name, _) in *row {
            assert!(COLUMNS.contains(name), "{name} is not a column");
        }
        csv.write_record(COLUMNS.iter().map(|column| {
            row.iter()
                .find(|(name, _)| name == column)
                .map_or("", |(_, cell)| cell)
        }))
        .unwrap();
    }
    csv.into_inner().unwrap()
}

fn zip_of(files: &[(&str, &[u8])]) -> Cursor<Vec<u8>> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in files {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        zip.write_all(bytes).unwrap();
    }
    let mut archive = zip.finish().unwrap();
    archive.set_position(0);
    archive
}

fn read(rows: &[&[(&str, &str)]]) -> Collection {
    read_export(zip_of(&[("collection.csv", &csv_of(rows))])).unwrap()
}

fn one(row: &[(&str, &str)]) -> OwnedCopy {
    let collection = read(&[row]);
    assert_eq!(collection.notes, []);
    collection.copies.into_iter().next().unwrap()
}

fn date(text: &str) -> Date {
    text.parse().unwrap()
}

/// A raw copy of a common book of the 1990s: nothing about it earns
/// more than the least effort.
const COMMON: [(&str, &str); 6] = [
    ("Copy ID", ROBOT),
    ("Series", "Astonishing Robot Tales"),
    ("Issue Number", "12"),
    ("Cover Date", "1994-06"),
    ("Grade", "9.2"),
    ("Grade Type", "raw"),
];

fn with<'a>(extra: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    let mut row: Vec<_> = COMMON
        .iter()
        .filter(|(name, _)| extra.iter().all(|(other, _)| other != name))
        .copied()
        .collect();
    row.extend_from_slice(extra);
    row
}

#[test]
fn a_copy_is_read_with_what_valuing_needs() {
    let copy = one(&[
        ("Copy ID", ROBOT),
        ("Series", "Astonishing Robot Tales"),
        ("Start Year", "1954"),
        ("Volume", "1"),
        ("Publisher", "Atomic Age Comics"),
        ("Issue Number", "'-1"),
        ("Cover Date", "1957-03"),
        ("Variant", "Rocket Cover"),
        ("Printing", "2"),
        ("Distribution", "newsstand"),
        ("Published", "2019"),
        ("Grade", "9.4"),
        ("Grade Type", "cgc"),
        ("Page Quality", "off_white_to_white"),
        ("Category", "comic"),
        ("Label", "Qualified"),
        ("Pedigree", "Mile Low"),
        ("Key Issue", "yes"),
        ("Key Reason", "First appearance of Tin Toy"),
    ]);
    assert_eq!(copy.copy_id, Uuid::parse_str(ROBOT).unwrap());
    assert_eq!(copy.line, 2);
    assert_eq!(copy.series, "Astonishing Robot Tales");
    assert_eq!(copy.start_year, Some(1954));
    assert_eq!(copy.volume, Some(1));
    assert_eq!(copy.publisher, "Atomic Age Comics");
    // The export's guard against a spreadsheet's formulas is taken off.
    assert_eq!(copy.number, "-1");
    assert_eq!(copy.cover_date.unwrap().to_string(), "1957-03");
    assert_eq!(copy.variant, "Rocket Cover");
    assert_eq!(copy.printing, Some(2));
    assert_eq!(copy.distribution, Some(Distribution::Newsstand));
    assert_eq!(copy.published.unwrap().to_string(), "2019");
    assert_eq!(copy.grade, Grade::parse("9.4"));
    assert_eq!(copy.grade_type, Some(GradeType::Cgc));
    assert_eq!(copy.page_quality, Some("off_white_to_white"));
    assert!(copy.key);
    assert_eq!(copy.key_reason, "First appearance of Tin Toy");
    assert!(copy.is_slab());
    assert_eq!(copy.category, Some(Category::Comic));
    assert_eq!(
        (copy.label.as_str(), copy.pedigree.as_str()),
        ("Qualified", "Mile Low")
    );
    assert_eq!((copy.binding, copy.book_condition), (None, None));
}

#[test]
fn a_collected_edition_is_read_with_its_binding_and_condition() {
    let copy = one(&[
        ("Copy ID", ROCKET),
        ("Series", "Astonishing Robot Tales Omnibus"),
        ("Category", "collected"),
        ("Issue Number", "1"),
        ("Binding", "oversized_hardcover"),
        ("Book Condition", "like_new"),
    ]);
    assert_eq!(copy.category, Some(Category::CollectedEdition));
    assert_eq!(copy.binding, Some(Binding::OversizedHardcover));
    assert_eq!(copy.book_condition, Some("like_new"));
    let facts = Facts::of(&copy);
    assert_eq!(
        (facts.category, facts.binding, facts.book_condition),
        (copy.category, copy.binding, copy.book_condition)
    );

    let unread = read(&[&with(&[
        ("Category", "poster"),
        ("Binding", "spiral"),
        ("Book Condition", "tatty"),
    ])]);
    let columns: Vec<_> = unread.notes.iter().map(|n| n.problem).collect();
    assert_eq!(
        columns,
        [
            RowProblem::Unread("Book Condition"),
            RowProblem::Unread("Category"),
            RowProblem::Unread("Binding"),
        ]
    );
}

#[test]
fn what_valuing_has_no_use_for_is_never_taken_out_of_the_file() {
    let collection = read(&[&with(&[
        ("Certificate Number", "PRIVATE-CERT"),
        ("Purchase Price", "PRIVATE-PRICE"),
        ("Seller", "PRIVATE-SELLER"),
        ("Storage Box", "PRIVATE-BOX"),
        ("Tags", "PRIVATE-TAG"),
        ("Notes", "PRIVATE-NOTE"),
        ("Front Photo", "PRIVATE-PHOTO"),
        (
            "Signatures",
            "Ada Penn | coa | PRIVATE-SIGNED-CERT | 2001-05-04 | PRIVATE-PLACE",
        ),
    ])]);
    assert_eq!(collection.notes, []);
    let kept = format!("{collection:?}");
    assert!(!kept.contains("PRIVATE"), "{kept}");
    // What a request may carry holds less still: not which copy it is,
    // nor who signed it.
    let sent = format!("{:?}", Facts::of(&collection.copies[0]));
    assert!(
        !sent.contains(ROBOT) && !sent.contains("Ada Penn"),
        "{sent}"
    );
}

#[test]
fn rows_that_cannot_be_used_are_left_out_and_named() {
    let collection = read(&[
        &COMMON,
        &[
            ("Copy ID", ""),
            ("Series", "Rocket Ranger"),
            ("Issue Number", "1"),
        ],
        &[("Copy ID", "not an id"), ("Series", "Rocket Ranger")],
        &with(&[("Issue Number", "13")]),
        &[("Copy ID", ROCKET), ("Series", " ")],
        &[
            ("Copy ID", RANGER),
            ("Series", "Rocket Ranger"),
            ("Issue Number", "2"),
        ],
    ]);
    let ids: Vec<String> = collection
        .copies
        .iter()
        .map(|c| c.copy_id.to_string())
        .collect();
    assert_eq!(ids, [ROBOT, RANGER]);
    let note = |line, problem| RowNote { line, problem };
    assert_eq!(
        collection.notes,
        [
            note(3, RowProblem::NoCopyId),
            note(4, RowProblem::NoCopyId),
            note(5, RowProblem::RepeatedCopyId),
            note(6, RowProblem::NoSeries),
        ]
    );
    assert!(collection.notes.iter().all(|n| n.problem.left_out()));
}

#[test]
fn a_row_is_named_by_its_line_whatever_the_rows_before_it_hold() {
    let collection = read(&[
        &with(&[("Key Reason", "First robot\r\nLast rocket\nOne more line")]),
        &[],
        &[("Series", "Rocket Ranger"), ("Issue Number", "1")],
    ]);
    assert_eq!(
        collection.copies[0].key_reason,
        "First robot Last rocket One more line"
    );
    assert_eq!(
        collection.notes,
        [RowNote {
            line: 6,
            problem: RowProblem::NoCopyId
        }]
    );
}

#[test]
fn a_cell_that_cannot_be_read_is_passed_over_and_named() {
    let collection = read(&[&with(&[
        ("Start Year", "nineteen"),
        ("Grade", "11.0"),
        ("Grade Type", "sealed"),
        ("Distribution", "subscription"),
        ("Cover Date", "1994-06-01"),
        ("Page Quality", "purple"),
        ("Key Issue", "maybe"),
    ])]);
    let copy = &collection.copies[0];
    assert_eq!(
        (
            copy.start_year,
            copy.grade,
            copy.grade_type,
            copy.distribution
        ),
        (None, None, None, None)
    );
    assert_eq!(
        (copy.cover_date, copy.page_quality, copy.key),
        (None, None, false)
    );
    let columns: Vec<&str> = collection
        .notes
        .iter()
        .map(|note| match note.problem {
            RowProblem::Unread(column) => column,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        columns,
        [
            "Start Year",
            "Cover Date",
            "Distribution",
            "Grade",
            "Grade Type",
            "Page Quality",
            "Key Issue"
        ]
    );
    assert!(collection.notes.iter().all(|n| !n.problem.left_out()));
}

#[test]
fn text_is_kept_on_one_line_and_within_a_length() {
    let long = "x".repeat(900);
    let copy = one(&with(&[
        ("Series", "Robot\u{202E}\nTales\u{0}  Weekly"),
        ("Key Reason", &long),
    ]));
    assert_eq!(copy.series, "Robot Tales Weekly");
    assert_eq!(copy.key_reason.chars().count(), 500);
}

#[test]
fn signatures_are_read_with_how_each_is_verified() {
    let copy = one(&with(&[(
        "Signatures",
        "Ada Penn | cgc_ss | 123 | 2001-05-04 | Tin Town | sketch | front_cover; \
         Penn\\; Ink \\| Co | witnessed; Bo Quill",
    )]));
    let signature = |name: &str, verification, sketch| Signature {
        name: name.into(),
        verification,
        sketch,
    };
    assert_eq!(
        copy.signatures,
        [
            signature("Ada Penn", Verification::CgcSignatureSeries, true),
            signature("Penn; Ink | Co", Verification::Witnessed, false),
            signature("Bo Quill", Verification::Unverified, false),
        ]
    );
}

#[test]
fn a_signature_verified_in_a_way_not_known_counts_as_unverified() {
    let collection = read(&[&with(&[("Signatures", "Ada Penn | notarised")])]);
    assert_eq!(
        collection.copies[0].signatures[0].verification,
        Verification::Unverified
    );
    assert_eq!(
        collection.notes[0].problem,
        RowProblem::Unread("Signatures")
    );
}

#[test]
fn recorded_values_say_when_a_copy_was_last_valued() {
    let copy = one(&with(&[(
        "Value History",
        "2025-01-10 | 40.00 | USD | Shop offer; \
         2026-12-25 | 280.00 | USD | Sold listings, high end of range $180-$280; \
         2026-03-02 | 0.004 | XAU | ",
    )]));
    assert_eq!(copy.values.len(), 3);
    assert_eq!(copy.values[1].usd_cents(), Some(28_000));
    assert_eq!(
        copy.values[1].source,
        "Sold listings, high end of range $180-$280"
    );
    assert_eq!(copy.values[2].usd_cents(), None);
    assert_eq!(copy.newest_value(), Some(date("2026-12-25")));
    assert!(copy.valued_since(date("2026-12-25")));
    assert!(!copy.valued_since(date("2026-12-26")));
    assert!(!one(&COMMON).valued_since(Date::MIN));
}

#[test]
fn a_file_that_is_not_a_full_export_is_refused() {
    let refused = |archive: Cursor<Vec<u8>>| read_export(archive).unwrap_err();
    assert!(matches!(
        refused(Cursor::new(b"Copy ID,Series\r\n".to_vec())),
        CollectionError::NotAnExport
    ));
    assert!(matches!(
        refused(zip_of(&[("README.txt", b"no collection here")])),
        CollectionError::NotAnExport
    ));
    assert!(matches!(
        refused(zip_of(&[("collection.csv", b"Copy ID,Series\r\n")])),
        CollectionError::MissingColumn("Issue Number")
    ));
    assert!(matches!(
        refused(zip_of(&[("collection.csv", b"")])),
        CollectionError::Unreadable
    ));
    assert!(matches!(
        refused(zip_of(&[(
            "collection.csv",
            b"Copy ID,Series,Issue Number\r\n\xFF\xFE,a,1\r\n"
        )])),
        CollectionError::Unreadable
    ));
}

#[test]
fn an_export_this_app_wrote_reads_back() {
    let mut book = Book::new(Category::Comic, "Astonishing Robot Tales");
    book.series.start_year = Some(1954);
    book.issue.number = Some(IssueNumber::new("7").unwrap());
    book.copy.grade = Grade::parse("8.0");
    book.copy.grade_type = Some(GradeType::Raw);
    let mut archive = Cursor::new(Vec::new());
    write_export(&[book], &mut archive).unwrap();
    archive.set_position(0);
    let collection = read_export(archive).unwrap();
    assert_eq!(collection.notes, []);
    let copy = &collection.copies[0];
    assert_eq!(
        (copy.series.as_str(), copy.number.as_str()),
        ("Astonishing Robot Tales", "7")
    );
    assert_eq!(
        (copy.start_year, copy.grade),
        (Some(1954), Grade::parse("8.0"))
    );
}

#[test]
fn effort_follows_what_a_copy_is() {
    let tier_of = |extra: &[(&str, &str)]| tier(&one(&with(extra)));
    assert_eq!(tier_of(&[]), Tier::C);
    // A slab, a signed book, and a book from before 1980 each get the
    // most.
    assert_eq!(tier_of(&[("Grade Type", "cbcs")]), Tier::A);
    assert_eq!(tier_of(&[("Signatures", "Ada Penn")]), Tier::A);
    assert_eq!(tier_of(&[("Cover Date", "1979-12")]), Tier::A);
    assert_eq!(
        tier_of(&[("Cover Date", ""), ("Start Year", "1962")]),
        Tier::A
    );
    // A key, a variant, and the 1980s get the middle.
    assert_eq!(tier_of(&[("Key Issue", "yes")]), Tier::B);
    assert_eq!(tier_of(&[("Key Reason", "First Tin Toy")]), Tier::B);
    assert_eq!(tier_of(&[("Variant", "Rocket Cover")]), Tier::B);
    assert_eq!(tier_of(&[("Cover Date", "1980-01")]), Tier::B);
    assert_eq!(tier_of(&[("Cover Date", "1989")]), Tier::B);
    assert_eq!(tier_of(&[("Cover Date", "1990-01")]), Tier::C);
    // A facsimile is as old as itself, not as the issue it reprints.
    assert_eq!(
        tier_of(&[("Cover Date", "1963-03"), ("Published", "2019-10")]),
        Tier::C
    );
    // Nothing known of its age earns nothing by age.
    assert_eq!(tier_of(&[("Cover Date", "")]), Tier::C);
}

#[test]
fn copies_alike_in_what_a_lookup_is_told_share_one() {
    let collection = read(&[
        &COMMON,
        &with(&[("Copy ID", ROCKET), ("Grade", "6.0")]),
        // The same book in the same grade, signed and kept elsewhere.
        &with(&[
            ("Copy ID", RANGER),
            ("Signatures", "Ada Penn | coa"),
            ("Storage Box", "B"),
        ]),
    ]);
    let found = groups(&collection.copies, &Scope::default());
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].copies, [0, 2]);
    assert_eq!(found[0].tier, Tier::A);
    assert_eq!(found[0].facts.grade, Grade::parse("9.2"));
    assert_eq!(
        (found[1].copies.as_slice(), found[1].tier),
        ([1].as_slice(), Tier::C)
    );
}

#[test]
fn a_run_takes_only_the_copies_in_its_scope() {
    let collection = read(&[
        &with(&[("Value History", "2026-12-25 | 3.00 | USD | ")]),
        &with(&[
            ("Copy ID", ROCKET),
            ("Value History", "2025-06-01 | 3.00 | USD | "),
        ]),
        &with(&[("Copy ID", RANGER), ("Grade Type", "cgc")]),
    ]);
    let taken = |scope: Scope| -> Vec<usize> {
        groups(&collection.copies, &scope)
            .into_iter()
            .flat_map(|group| group.copies)
            .collect()
    };
    assert_eq!(taken(Scope::default()), [0, 1, 2]);
    let since = Scope {
        not_valued_since: Some(date("2026-01-01")),
        ..Scope::default()
    };
    assert_eq!(taken(since), [1, 2]);
    let slabs = Scope {
        tier: Some(Tier::A),
        ..Scope::default()
    };
    assert_eq!(taken(slabs), [2]);
    let series = |name: &str| Scope {
        series: Some(name.into()),
        ..Scope::default()
    };
    assert_eq!(taken(series("astonishing  robot TALES")), [0, 1, 2]);
    assert!(taken(series("Astonishing Robot")).is_empty());
}

#[test]
fn a_source_reads_as_the_values_already_recorded_do() {
    assert_eq!(
        source(Basis::Sold, 246_400, 360_000),
        "Sold listings, high end of range $2,464-$3,600"
    );
    assert_eq!(
        source(Basis::SoldUngraded, 13_000, 19_000),
        "Sold listings, grade not stated, high end of range $130-$190"
    );
    assert_eq!(
        source(Basis::Interpolated, 400, 1_000),
        "Sold listings at nearby grades, high end of range $4-$10"
    );
    assert_eq!(
        source(Basis::Asking, 300, 1_000),
        "Asking prices, high end of range $3-$10"
    );
    assert_eq!(
        source(Basis::Estimate, 100, 400),
        "Estimate, no sales found, high end of range $1-$4"
    );
    assert_eq!(dollars(125_050), "$1,250.50");
    assert_eq!(dollars(100_000_000), "$1,000,000");
    assert_eq!(dollars(5), "$0.05");
    for basis in Basis::ALL {
        assert_eq!(Basis::from_code(basis.code()), Some(basis));
        assert!(source(basis, 0, i64::MAX).chars().count() <= MAX_SOURCE);
    }
}

#[test]
fn the_values_file_states_the_high_end_for_each_copy() {
    let collection = read(&[
        &with(&[("Variant", "=Rocket Cover")]),
        &with(&[
            ("Copy ID", ROCKET),
            ("Issue Number", "'-1"),
            ("Grade", ""),
            ("Grade Type", ""),
        ]),
    ]);
    let rows = [
        ValueRow::of(
            &collection.copies[0],
            date("2027-01-05"),
            (18_000, 28_000),
            Basis::Sold,
        ),
        ValueRow::of(
            &collection.copies[1],
            date("2027-01-06"),
            (150, 450),
            Basis::Estimate,
        ),
    ];
    let mut out = Vec::new();
    write_values_file(&rows, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        format!(
            "Copy ID,Date,Value,Currency,Source,Series,Issue Number,Variant,Grade,Grade Type\r\n\
             {ROBOT},2027-01-05,280.00,USD,\"Sold listings, high end of range $180-$280\",\
             Astonishing Robot Tales,12,'=Rocket Cover,9.2,raw\r\n\
             {ROCKET},2027-01-06,4.50,USD,\"Estimate, no sales found, high end of range $1.50-$4.50\",\
             Astonishing Robot Tales,'-1,,,\r\n"
        )
    );
}

#[test]
fn a_values_file_that_cannot_be_right_is_not_written() {
    let collection = read(&[&COMMON]);
    let row = |low_cents, high_cents| {
        ValueRow::of(
            &collection.copies[0],
            date("2027-01-05"),
            (low_cents, high_cents),
            Basis::Sold,
        )
    };
    let written = |rows: &[ValueRow<'_>]| {
        let mut out = Vec::new();
        let result = write_values_file(rows, &mut out);
        assert!(result.is_ok() || out.is_empty());
        result
    };
    assert!(written(&[row(0, 0)]).is_ok());
    assert!(matches!(
        written(&[row(500, 400)]),
        Err(ValuesFileError::BadRange(0))
    ));
    assert!(matches!(
        written(&[row(-1, 400)]),
        Err(ValuesFileError::BadRange(0))
    ));
    assert!(matches!(
        written(&[row(100, 400), row(100, 500)]),
        Err(ValuesFileError::Repeated(1))
    ));
}

fn signer(name: &str, slab: (i64, i64), percent: u32, certificate: (i64, i64)) -> Signer {
    Signer {
        name: name.into(),
        slab_low: slab.0,
        slab_high: slab.1,
        slab_percent: percent,
        certificate_low: certificate.0,
        certificate_high: certificate.1,
        rests_on: "Three pairs of signed and unsigned sales".into(),
        researched: "2027-01-05".into(),
    }
}

/// A sought-after signer and one whose signature adds little.
fn table() -> SignerTable {
    let mut table = SignerTable::default();
    assert!(table.set(signer("Ada Penn", (10_000, 20_000), 25, (4_000, 8_000))));
    assert!(table.set(signer("Bo Quill", (1_500, 3_000), 10, (1_000, 2_000))));
    table
}

fn signed(name: &str, verification: Verification, sketch: bool) -> Signature {
    Signature {
        name: name.into(),
        verification,
        sketch,
    }
}

fn added(
    signatures: &[Signature],
    grade_type: Option<GradeType>,
    unsigned: (i64, i64),
) -> (i64, i64, Vec<PremiumKind>) {
    let premium = premium(signatures, grade_type, unsigned, &table());
    let kinds = premium.parts.iter().map(|part| part.kind).collect();
    (premium.low, premium.high, kinds)
}

#[test]
fn a_signature_adds_by_how_it_is_verified() {
    use PremiumKind::{Certificate, OnSlab, Unverified, Witnessed};
    let cheap = (5_000, 9_000);
    let one = |verification, sketch, grade_type| {
        added(
            &[signed("Ada Penn", verification, sketch)],
            grade_type,
            cheap,
        )
    };
    let cgc = Some(GradeType::Cgc);
    let raw = Some(GradeType::Raw);
    assert_eq!(
        one(Verification::CgcSignatureSeries, false, cgc),
        (10_000, 20_000, vec![OnSlab])
    );
    assert_eq!(
        one(Verification::CbcsWitnessed, false, Some(GradeType::Cbcs)),
        (10_000, 20_000, vec![OnSlab])
    );
    // A slab's kind of verification on a book no longer in its slab is
    // worth what a certificate is.
    assert_eq!(
        one(Verification::CgcSignatureSeries, false, raw),
        (4_000, 8_000, vec![Certificate])
    );
    assert_eq!(
        one(Verification::Coa, false, raw),
        (4_000, 8_000, vec![Certificate])
    );
    assert_eq!(
        one(Verification::Jsa, false, cgc),
        (4_000, 8_000, vec![Certificate])
    );
    assert_eq!(
        one(Verification::Witnessed, false, raw),
        (2_000, 4_000, vec![Witnessed])
    );
    assert_eq!(
        one(Verification::Witnessed, true, raw),
        (4_000, 8_000, vec![Witnessed])
    );
    assert_eq!(
        one(Verification::Unverified, true, raw),
        (0, 0, vec![Unverified])
    );
    // Seen signed by someone whose signature adds little: nothing,
    // unless they drew a sketch.
    let minor = |sketch| {
        added(
            &[signed("Bo Quill", Verification::Witnessed, sketch)],
            raw,
            cheap,
        )
    };
    assert_eq!(minor(false), (0, 0, vec![Witnessed]));
    assert_eq!(minor(true), (1_000, 2_000, vec![Witnessed]));
}

#[test]
fn a_signature_on_a_dear_slab_adds_a_share_of_its_price() {
    let on_slab = [signed("Ada Penn", Verification::CgcSignatureSeries, false)];
    let cgc = Some(GradeType::Cgc);
    // Up to a thousand dollars the fixed premium stands.
    assert_eq!(added(&on_slab, cgc, (80_000, 100_000)).1, 20_000);
    // Above it a quarter of the high end, and six tenths of a quarter
    // of the low end, where those are more.
    assert_eq!(added(&on_slab, cgc, (200_000, 300_000)).0, 30_000);
    assert_eq!(added(&on_slab, cgc, (200_000, 300_000)).1, 75_000);
    assert_eq!(added(&on_slab, cgc, (40_000, 100_100)).0, 10_000);
    // A certificate's premium takes no share.
    let coa = [signed("Ada Penn", Verification::Coa, false)];
    assert_eq!(added(&coa, cgc, (200_000, 300_000)).1, 8_000);
}

#[test]
fn of_several_signatures_the_largest_counts_in_full_and_the_rest_at_half() {
    let signatures = [
        signed("Bo Quill", Verification::Coa, false),
        signed("Ada Penn", Verification::Coa, false),
        signed("Cy Nib", Verification::Coa, false),
    ];
    let premium = premium(&signatures, Some(GradeType::Raw), (5_000, 9_000), &table());
    let names: Vec<&str> = premium.parts.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["Ada Penn", "Bo Quill", "Cy Nib"]);
    assert_eq!(
        (premium.parts[0].low, premium.parts[0].high),
        (4_000, 8_000)
    );
    assert_eq!((premium.parts[1].low, premium.parts[1].high), (500, 1_000));
    assert_eq!((premium.low, premium.high), (4_500, 9_000));
    // A signer the table does not know adds nothing and is named, so
    // the owner can have them researched.
    assert_eq!(premium.parts[2].kind, PremiumKind::NoEntry);
    assert_eq!(premium.missing().collect::<Vec<_>>(), ["Cy Nib"]);
}

#[test]
fn the_table_knows_a_signer_by_name_however_it_is_spaced_or_cased() {
    let mut table = table();
    assert_eq!(table.get(" ada   PENN ").unwrap().slab_high, 20_000);
    assert!(table.set(signer("ADA PENN", (1, 2), 0, (3, 4))));
    assert_eq!(table.signers().len(), 2);
    assert_eq!(table.get("Ada Penn").unwrap().certificate_high, 4);
    table.remove("ada penn");
    assert!(table.get("Ada Penn").is_none());
}

#[test]
fn a_premium_that_cannot_be_is_not_taken() {
    let mut table = SignerTable::default();
    assert!(!table.set(signer("  ", (1, 2), 0, (1, 2))));
    assert!(!table.set(signer("Ada Penn", (3, 2), 0, (1, 2))));
    assert!(!table.set(signer("Ada Penn", (1, 2), 0, (-1, 2))));
    assert!(!table.set(signer("Ada Penn", (1, 2), 1_001, (1, 2))));
    assert!(!table.set(signer("Ada Penn", (1, 100_000_001), 0, (1, 2))));
    let mut undated = signer("Ada Penn", (1, 2), 0, (1, 2));
    undated.researched = "last week".into();
    assert!(!table.set(undated));
    assert!(table.signers().is_empty());
}

#[test]
fn the_table_reads_back_as_written_and_strictly() {
    let table = table();
    let text = table.to_json();
    assert_eq!(SignerTable::from_json(&text).unwrap(), table);
    assert!(SignerTable::from_json(&text.replace("\"version\": 1", "\"version\": 2")).is_err());
    // A field the table does not have, or a premium `set` would refuse.
    assert!(SignerTable::from_json(&text.replace("\"rests_on\"", "\"command\"")).is_err());
    assert!(SignerTable::from_json(&text.replace("20000", "-5")).is_err());
    assert!(SignerTable::from_json("{}").is_err());
}

#[test]
fn the_signer_table_is_kept_in_a_private_file() {
    let dir = std::env::temp_dir().join(format!("assistant-signers-test-{}", std::process::id()));
    let path = dir.join("signers.json");
    assert_eq!(SignerTable::load(&path), Ok(SignerTable::default()));
    let table = table();
    table.save(&path).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert_eq!(SignerTable::load(&path), Ok(table));
    std::fs::write(&path, "{\"version\":1,\"signers\":[{}]}").unwrap();
    assert!(SignerTable::load(&path).is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}
