//! What a run comes to, from runs against a scripted provider. Every
//! book, signer and answer is made up.

use std::sync::Mutex;

use super::run_tests::{PAGE, Scripted, id, one_at_a_time, sit, today};
use super::*;
use crate::date::Date;
use crate::model::Confidence;

/// A run over three books, all priced at $3 to $5: one copy unsigned,
/// one signed with a certificate, one a slab whose label verifies two
/// signatures, and one signed with nothing to verify it.
fn priced() -> ValueRun {
    let csv = format!(
        "Copy ID,Series,Issue Number,Variant,Grade,Grade Type,Signatures\r\n\
         {},Astonishing Robot Tales,1,,9.2,raw,\r\n\
         {},Astonishing Robot Tales,1,,9.2,raw,Ada Penn | coa\r\n\
         {},Astonishing Robot Tales,2,=Rocket Cover,9.6,cgc,\"Ada Penn | cgc_ss | | | | sketch; Bo Quill | cgc_ss\"\r\n\
         {},Astonishing Robot Tales,3,,,,Cy Nib | unverified\r\n",
        id(1),
        id(2),
        id(3),
        id(4)
    );
    let collection = read_csv(csv.as_bytes()).unwrap();
    assert_eq!(collection.notes, []);
    let run = Mutex::new(ValueRun::new(
        &collection.copies,
        &Scope::default(),
        today(),
    ));
    sit(&Scripted::sound(), &run, &one_at_a_time(), None);
    let run = run.into_inner().unwrap();
    assert_eq!(run.counts().priced, 3);
    run
}

fn signer(name: &str, slab: (i64, i64), certificate: (i64, i64)) -> Signer {
    Signer {
        name: name.into(),
        slab_low: slab.0,
        slab_high: slab.1,
        slab_percent: 25,
        certificate_low: certificate.0,
        certificate_high: certificate.1,
        rests_on: "Three pairs of signed and unsigned sales".into(),
        researched: "2026-12-27".into(),
    }
}

fn table() -> SignerTable {
    let mut table = SignerTable::default();
    assert!(table.set(signer("Ada Penn", (10_000, 20_000), (4_000, 8_000))));
    assert!(table.set(signer("Bo Quill", (1_500, 3_000), (1_000, 2_000))));
    table
}

fn values_text(run: &ValueRun, table: &SignerTable) -> (usize, String) {
    let mut out = Vec::new();
    let count = write_values(run, table, &mut out).unwrap();
    (count, String::from_utf8(out).unwrap())
}

fn detail(run: &ValueRun, table: &SignerTable) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    write_detail(run, table, &mut out).unwrap();
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .from_reader(out.as_slice());
    reader
        .records()
        .map(|record| record.unwrap().iter().map(str::to_owned).collect())
        .collect()
}

fn cell<'a>(rows: &'a [Vec<String>], row: usize, column: &str) -> &'a str {
    let at = rows[0].iter().position(|name| name == column).unwrap();
    &rows[row][at]
}

#[test]
fn a_signature_adds_its_premium_and_caps_the_confidence() {
    let mut run = priced();
    // The scripted answers come at medium; say the first was surer.
    for group in &mut run.groups {
        if let State::Priced(value) = &mut group.state {
            value.confidence = Confidence::High;
        }
    }
    let table = table();
    let values = copy_values(&run, &table);
    let ranges: Vec<(i64, i64, Confidence)> = values
        .iter()
        .map(|value| (value.low_cents, value.high_cents, value.confidence))
        .collect();
    assert_eq!(
        ranges,
        [
            (300, 500, Confidence::High),
            // A certificate's premium on a raw book.
            (4_300, 8_500, Confidence::Medium),
            // The slab's larger premium in full, the other at half.
            (11_050, 22_000, Confidence::Medium),
            // A signature nothing verifies adds nothing and waits for
            // no entry.
            (300, 500, Confidence::High),
        ]
    );
    assert!(values.iter().all(|value| value.included));
    assert_eq!(values[1].group, 0);
    let (count, text) = values_text(&run, &table);
    assert_eq!(count, 4);
    assert_eq!(
        text,
        format!(
            "Copy ID,Date,Value,Currency,Source,Series,Issue Number,Variant,Grade,Grade Type\r\n\
             {},2026-12-27,5.00,USD,\"Sold listings, grade not stated, high end of range $3-$5\",\
             Astonishing Robot Tales,1,,9.2,raw\r\n\
             {},2026-12-27,85.00,USD,\"Sold listings, grade not stated, high end of range $43-$85\",\
             Astonishing Robot Tales,1,,9.2,raw\r\n\
             {},2026-12-27,220.00,USD,\"Sold listings, grade not stated, high end of range $110.50-$220\",\
             Astonishing Robot Tales,2,'=Rocket Cover,9.6,cgc\r\n\
             {},2026-12-27,5.00,USD,\"Sold listings, grade not stated, high end of range $3-$5\",\
             Astonishing Robot Tales,3,,,\r\n",
            id(1),
            id(2),
            id(3),
            id(4)
        )
    );
}

#[test]
fn a_copy_waits_for_its_signer_s_entry() {
    let run = priced();
    let mut table = SignerTable::default();
    let values = copy_values(&run, &table);
    let included: Vec<bool> = values.iter().map(|value| value.included).collect();
    assert_eq!(included, [true, false, false, true]);
    assert_eq!(
        values[2].waits_for().collect::<Vec<_>>(),
        ["Ada Penn", "Bo Quill"]
    );
    assert_eq!(values_text(&run, &table).0, 2);
    // The signers a premium depends on, most copies first; the one
    // whose signature nothing verifies is not among them.
    assert_eq!(
        signers_of(&run),
        [("Ada Penn".to_owned(), 2), ("Bo Quill".to_owned(), 1)]
    );
    // An entry of nothing is still an entry.
    assert!(table.set(signer("ada  penn", (0, 0), (0, 0))));
    let values = copy_values(&run, &table);
    assert!(values[1].included && !values[2].included);
    assert_eq!((values[1].low_cents, values[1].high_cents), (300, 500));
    let rows = detail(&run, &table);
    assert_eq!(cell(&rows, 2, "In Values File"), "yes");
    assert_eq!(
        cell(&rows, 3, "In Values File"),
        "no: no premium known yet for Bo Quill"
    );
}

#[test]
fn an_edition_that_only_exists_signed_gains_no_premium() {
    let mut run = priced();
    run.set_signed_as_sold(id(2).parse().unwrap(), true);
    let run = ValueRun::from_json(&run.to_json()).unwrap();
    let table = table();
    let values = copy_values(&run, &table);
    assert_eq!((values[1].low_cents, values[1].high_cents), (300, 500));
    assert!(values[1].included && values[1].premium.parts.is_empty());
    let rows = detail(&run, &table);
    assert_eq!(
        cell(&rows, 2, "Signatures"),
        "Priced as the signed edition; no separate signature premium."
    );
    assert_eq!(cell(&rows, 2, "Premium High"), "0.00");
    assert_eq!(
        cell(&rows, 3, "Signatures"),
        "Ada Penn: verified on the slab, with a sketch, $100-$200; \
         Bo Quill: verified on the slab, $7.50-$15"
    );
}

#[test]
fn the_owner_s_tick_and_range_decide_what_is_written() {
    let mut run = priced();
    let table = table();
    run.include(0, false);
    assert_eq!(values_text(&run, &table).0, 2);
    // A range of the owner's own is dated the day they set it and goes
    // in, resting on what the lookup found.
    let later = Date::new(2027, 1, 3).unwrap();
    assert!(run.set_range(0, Some((1_000, 2_000)), later));
    let run = ValueRun::from_json(&run.to_json()).unwrap();
    let values = copy_values(&run, &table);
    assert!(values[0].included && values[0].unsigned.own);
    assert_eq!(values[0].unsigned.date, later);
    assert_eq!((values[1].low_cents, values[1].high_cents), (5_000, 10_000));
    let (_, text) = values_text(&run, &table);
    assert!(text.contains(
        "2027-01-03,20.00,USD,\"Sold listings, grade not stated, high end of range $10-$20\""
    ));
    let mut run = run;
    assert!(run.set_range(0, None, later));
    assert_eq!(copy_values(&run, &table)[0].high_cents, 500);
}

#[test]
fn a_book_no_lookup_priced_can_take_the_owner_s_estimate() {
    let mut run = priced();
    let table = table();
    run.groups[2].state = State::NotPriced {
        why: "No sale or listing was found.".into(),
        research: String::new(),
    };
    run.groups[2].priced_on = None;
    run.retry(1);
    assert_eq!(copy_values(&run, &table).len(), 2);
    assert!(run.set_range(2, Some((100, 400)), today()));
    let values = copy_values(&run, &table);
    assert_eq!(values.len(), 3);
    assert_eq!(values[2].unsigned.basis, Basis::Estimate);
    assert_eq!(values[2].confidence, Confidence::Low);
    let (_, text) = values_text(&run, &table);
    assert!(text.contains("4.00,USD,\"Estimate, no sales found, high end of range $1-$4\""));
    let rows = detail(&run, &table);
    assert_eq!(rows.len(), 5);
    assert_eq!(cell(&rows, 3, "Status"), "not yet looked up");
    assert_eq!(cell(&rows, 3, "Value"), "");
    assert_eq!(
        cell(&rows, 4, "Status"),
        "your range; no price found: No sale or listing was found."
    );
}

#[test]
fn the_detail_file_holds_what_the_values_file_cannot() {
    let mut run = priced();
    if let State::Priced(value) = &mut run.groups[0].state {
        value.difference = "The pages show the publisher as Tinplate Press.".into();
        value.flags = vec!["its newest sale is from 2024-03".into()];
        value.signed_sales = "=A signed copy sold for $40.".into();
    }
    run.groups[0].review.answered = Some(("Which cover?".into(), "The rocket cover".into()));
    let rows = detail(&run, &table());
    assert_eq!(rows[0], DETAIL_COLUMNS);
    assert_eq!(rows.len(), 5);
    let expected = [
        ("Copy ID", id(2)),
        ("Line", "3".to_owned()),
        ("Series", "Astonishing Robot Tales".to_owned()),
        ("Issue Number", "1".to_owned()),
        ("Grade", "9.2".to_owned()),
        ("Grade Type", "raw".to_owned()),
        ("Tier", "A".to_owned()),
        ("Status", "priced".to_owned()),
        ("In Values File", "yes".to_owned()),
        ("Date", "2026-12-27".to_owned()),
        ("Value", "85.00".to_owned()),
        ("Range Low", "43.00".to_owned()),
        ("Range High", "85.00".to_owned()),
        ("Unsigned Low", "3.00".to_owned()),
        ("Unsigned High", "5.00".to_owned()),
        ("Premium Low", "40.00".to_owned()),
        ("Premium High", "80.00".to_owned()),
        ("Signatures", "Ada Penn: certificate, $40-$80".to_owned()),
        ("Basis", "sold_ungraded".to_owned()),
        ("Confidence", "medium".to_owned()),
        ("Newest Sale", "2026-12".to_owned()),
        ("Edition Priced", "Astonishing Robot Tales, raw".to_owned()),
        ("Note", "Three raw sales.".to_owned()),
        ("Question", "Which cover?".to_owned()),
        ("Answer", "The rocket cover".to_owned()),
        (
            "Record Difference",
            "The pages show the publisher as Tinplate Press.".to_owned(),
        ),
        ("Flags", "its newest sale is from 2024-03".to_owned()),
        // What a spreadsheet would read as a formula is guarded.
        ("Signed Sales", "'=A signed copy sold for $40.".to_owned()),
        ("Sources", PAGE.to_owned()),
    ];
    for (column, value) in expected {
        assert_eq!(cell(&rows, 2, column), value, "{column}");
    }
    assert_eq!(cell(&rows, 3, "Variant"), "'=Rocket Cover");
}
