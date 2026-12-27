//! Valuing a collection: reading a MyLongboxDB full export, deciding
//! what to look up, pricing each copy, adding what signatures are worth,
//! and writing the values file MyLongboxDB reads.

mod collection;
mod file;
mod lookup;
mod output;
mod plan;
mod prompts;
mod run;
mod signers;

#[cfg(test)]
mod lookup_tests;
#[cfg(test)]
mod output_tests;
#[cfg(test)]
mod run_tests;
#[cfg(test)]
mod tests;

pub use collection::{
    BOOK_CONDITIONS, Collection, CollectionError, MAX_CSV_BYTES, OwnedCopy, PAGE_QUALITIES,
    RecordedValue, RowNote, RowProblem, Signature, read_csv, read_export,
};
pub use file::{
    Basis, MAX_SOURCE, VALUE_COLUMNS, ValueRow, ValuesFileError, dollars, source, write_values_file,
};
pub use lookup::{
    MAX_ANSWER, SignerFinding, SignerOutcome, SignerSettings, Subject, Valuation, ValueSettings,
    Valued, estimate_signer, estimate_value, planned_value, price_page, research_signer,
    value_copy,
};
pub use output::{
    CopyValue, DETAIL_COLUMNS, Settled, copy_values, signers_of, write_detail, write_values,
};
pub use plan::{Facts, Group, Scope, Tier, groups, tier};
pub use prompts::PROMPT_VERSION;
pub use run::{
    Counts, DEFAULT_WORKERS, OwnRange, Review, RunCopy, RunGroup, State, Stopped, ValueEvent,
    ValueOptions, ValueRun, ValueSummary, run_values,
};
pub use signers::{Premium, PremiumKind, PremiumPart, Signer, SignerTable, premium};
