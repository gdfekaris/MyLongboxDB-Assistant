//! What a signature adds to a book's price.
//!
//! A book is priced as if nobody had signed it, and a premium is added
//! from one table of signers, so that two books the same person signed
//! gain alike. The table is the owner's: each signer's premiums are
//! researched, shown with what they rest on, and theirs to change.

use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::date::Date;
use crate::lookup::clean;
use crate::model::{GradeType, Verification};
use crate::results::write_private;

use super::collection::Signature;

/// The format written; a table of another one is not read.
const VERSION: u32 = 1;
/// The most signers a table may hold, and the longest text kept for one.
const MAX_SIGNERS: usize = 5_000;
const MAX_NAME: usize = 200;
const MAX_TEXT: usize = 2_000;
/// A table file larger than this is not read.
const MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;
/// No premium is larger than this: a million dollars, in cents.
const MAX_CENTS: i64 = 1_000_000 * 100;

/// Above this unsigned price a signature on a slab adds a share of the
/// book's price where that is more than the signer's fixed premium: a
/// signature adds more to a dear book than to a cheap one.
const SHARE_ABOVE_CENTS: i64 = 1_000 * 100;
/// A signer whose certificate premium reaches this is one whose
/// signature the owner saw given still counts for something.
const MAJOR_FROM_CENTS: i64 = 50 * 100;

/// One signer's premiums, in cents.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Signer {
    pub name: String,
    /// Added to a slab whose label verifies the signature.
    pub slab_low: i64,
    pub slab_high: i64,
    /// The share of a dear slab's price a verified signature adds, in
    /// hundredths.
    pub slab_percent: u32,
    /// Added to a raw book signed with a certificate.
    pub certificate_low: i64,
    pub certificate_high: i64,
    /// What the premiums rest on, in the words of the research.
    pub rests_on: String,
    /// The day the premiums were researched, `YYYY-MM-DD`, or empty for
    /// ones the owner entered.
    pub researched: String,
}

impl Signer {
    /// The signer with every text cleaned, or `None` if a number is out
    /// of range or the name is empty.
    pub(super) fn checked(mut self) -> Option<Self> {
        self.name = clean(&self.name, MAX_NAME);
        self.rests_on = clean(&self.rests_on, MAX_TEXT);
        self.researched = self.researched.trim().to_owned();
        let range = |low: i64, high: i64| {
            (0..=MAX_CENTS).contains(&low) && (low..=MAX_CENTS).contains(&high)
        };
        let dated = self.researched.is_empty() || self.researched.parse::<Date>().is_ok();
        (!self.name.is_empty()
            && range(self.slab_low, self.slab_high)
            && range(self.certificate_low, self.certificate_high)
            && self.slab_percent <= 1_000
            && dated)
            .then_some(self)
    }
}

/// A name as two spellings of it are told to be one signer's.
fn folded(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    version: u32,
    signers: Vec<Signer>,
}

/// The signers whose premiums are known.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SignerTable {
    signers: Vec<Signer>,
}

impl SignerTable {
    pub fn signers(&self) -> &[Signer] {
        &self.signers
    }

    pub fn get(&self, name: &str) -> Option<&Signer> {
        let name = folded(name);
        self.signers.iter().find(|s| folded(&s.name) == name)
    }

    /// Puts a signer in the table, in place of the entry of the same
    /// name if there is one. Returns whether it was taken: an entry with
    /// no name, or with a premium below nothing, above a million
    /// dollars, or whose low end is above its high end, is not.
    pub fn set(&mut self, signer: Signer) -> bool {
        let Some(signer) = signer.checked() else {
            return false;
        };
        let name = folded(&signer.name);
        match self.signers.iter().position(|s| folded(&s.name) == name) {
            Some(at) => self.signers[at] = signer,
            None if self.signers.len() < MAX_SIGNERS => self.signers.push(signer),
            None => return false,
        }
        true
    }

    pub fn remove(&mut self, name: &str) {
        let name = folded(name);
        self.signers.retain(|s| folded(&s.name) != name);
    }

    /// The table as the text it is kept as.
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(&File {
            version: VERSION,
            signers: self.signers.clone(),
        })
        .expect("a table of text and whole numbers is always JSON")
    }

    /// Reads a kept table as strictly as it was built: an entry `set`
    /// would refuse makes the whole file unreadable, as a file that has
    /// been altered is not one to take half of.
    pub fn from_json(text: &str) -> Result<Self, String> {
        let file: File = serde_json::from_str(text).map_err(|e| e.to_string())?;
        if file.version != VERSION {
            return Err(format!(
                "signer table version {} is not known",
                file.version
            ));
        }
        let mut table = Self::default();
        for signer in file.signers {
            let name = clean(&signer.name, 40);
            if !table.set(signer) {
                return Err(format!(
                    "the entry for \u{201c}{name}\u{201d} cannot be used"
                ));
            }
        }
        Ok(table)
    }

    /// Writes the table at `path`, readable and writable by the owner
    /// only, whole or not at all.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
        write_private(path, self.to_json().as_bytes())
    }

    /// The table kept at `path`; an empty one if there is no file.
    pub fn load(path: &Path) -> Result<Self, String> {
        let file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.to_string()),
        };
        let mut text = String::new();
        file.take(MAX_FILE_BYTES + 1)
            .read_to_string(&mut text)
            .map_err(|e| e.to_string())?;
        if u64::try_from(text.len()).unwrap_or(u64::MAX) > MAX_FILE_BYTES {
            return Err("the signer table is too large".into());
        }
        Self::from_json(&text)
    }
}

/// Why a signature adds what it does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PremiumKind {
    /// The slab's label verifies the signature.
    OnSlab,
    /// A raw book with a certificate, or one authenticated some other
    /// way than on the slab it is in.
    Certificate,
    /// The owner saw it signed.
    Witnessed,
    /// Nothing says the signature is real, so it adds nothing.
    Unverified,
    /// The table has no entry for the signer, so nothing is added until
    /// it has.
    NoEntry,
}

/// What one signature adds, in cents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PremiumPart {
    pub name: String,
    pub kind: PremiumKind,
    pub sketch: bool,
    pub low: i64,
    pub high: i64,
}

/// What a copy's signatures add to its unsigned price, in cents.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Premium {
    pub low: i64,
    pub high: i64,
    /// Each signature's share, largest first.
    pub parts: Vec<PremiumPart>,
}

impl Premium {
    /// Signers the table has no entry for.
    pub fn missing(&self) -> impl Iterator<Item = &str> {
        self.parts
            .iter()
            .filter(|p| p.kind == PremiumKind::NoEntry)
            .map(|p| p.name.as_str())
    }
}

/// Half of an amount, a half cent rounded up.
fn half(cents: i64) -> i64 {
    (cents + 1) / 2
}

/// `percent` hundredths of an amount, to the nearest cent.
fn share(cents: i64, percent: u32) -> i64 {
    cents.saturating_mul(i64::from(percent)).saturating_add(50) / 100
}

fn on_slab(verification: Verification) -> bool {
    matches!(
        verification,
        Verification::CgcSignatureSeries
            | Verification::CgcJsa
            | Verification::Cbcs
            | Verification::CbcsWitnessed
    )
}

/// What `signatures` add to a copy priced unsigned at `unsigned` (low,
/// high, in cents).
///
/// A signature verified on the copy's slab earns the signer's slab
/// premium, or their share of a dear book's price if that is more. One
/// with a certificate earns the certificate premium. One the owner saw
/// given earns half of that for a signer whose signature is sought
/// after, all of it with a sketch, and nothing otherwise. One nothing
/// verifies earns nothing. Of several, the largest counts in full and
/// each other at half: a second signature does not add what the first
/// did.
pub fn premium(
    signatures: &[Signature],
    grade_type: Option<GradeType>,
    unsigned: (i64, i64),
    table: &SignerTable,
) -> Premium {
    let slabbed = matches!(grade_type, Some(GradeType::Cgc | GradeType::Cbcs));
    let mut parts: Vec<PremiumPart> = signatures
        .iter()
        .map(|signature| {
            let part = |kind, low, high| PremiumPart {
                name: signature.name.clone(),
                kind,
                sketch: signature.sketch,
                low,
                high,
            };
            // A signature nothing verifies adds nothing whoever gave
            // it, so it waits for no entry.
            if signature.verification == Verification::Unverified {
                return part(PremiumKind::Unverified, 0, 0);
            }
            let Some(signer) = table.get(&signature.name) else {
                return part(PremiumKind::NoEntry, 0, 0);
            };
            let certificate = (signer.certificate_low, signer.certificate_high);
            match signature.verification {
                v if on_slab(v) && slabbed => {
                    let (mut low, mut high) = (signer.slab_low, signer.slab_high);
                    if unsigned.1 > SHARE_ABOVE_CENTS {
                        // The low end takes a smaller share: what the
                        // book is worth at least, and the signature on
                        // it at least.
                        low = low.max(share(share(unsigned.0, signer.slab_percent), 60));
                        high = high.max(share(unsigned.1, signer.slab_percent));
                    }
                    part(PremiumKind::OnSlab, low, high)
                }
                v if on_slab(v) => part(PremiumKind::Certificate, certificate.0, certificate.1),
                Verification::Coa | Verification::Jsa | Verification::Pgx => {
                    part(PremiumKind::Certificate, certificate.0, certificate.1)
                }
                Verification::Witnessed if signature.sketch => {
                    part(PremiumKind::Witnessed, certificate.0, certificate.1)
                }
                Verification::Witnessed if certificate.1 >= MAJOR_FROM_CENTS => part(
                    PremiumKind::Witnessed,
                    half(certificate.0),
                    half(certificate.1),
                ),
                Verification::Witnessed => part(PremiumKind::Witnessed, 0, 0),
                _ => part(PremiumKind::Unverified, 0, 0),
            }
        })
        .collect();
    parts.sort_by_key(|part| std::cmp::Reverse(part.high));
    for part in parts.iter_mut().skip(1) {
        part.low = half(part.low);
        part.high = half(part.high);
    }
    Premium {
        low: parts.iter().map(|p| p.low).sum(),
        high: parts.iter().map(|p| p.high).sum(),
        parts,
    }
}
