//! Valuing a collection: reading a MyLongboxDB full export, deciding
//! what to look up, adding what signatures are worth, and writing the
//! values file MyLongboxDB reads.

mod collection;
mod file;
mod plan;
mod signers;

#[cfg(test)]
mod tests;

pub use collection::{
    Collection, CollectionError, MAX_CSV_BYTES, OwnedCopy, PAGE_QUALITIES, RecordedValue, RowNote,
    RowProblem, Signature, read_csv, read_export,
};
pub use file::{
    Basis, MAX_SOURCE, VALUE_COLUMNS, ValueRow, ValuesFileError, dollars, source, write_values_file,
};
pub use plan::{Facts, Group, Scope, Tier, groups, tier};
pub use signers::{Premium, PremiumKind, PremiumPart, Signer, SignerTable, premium};
