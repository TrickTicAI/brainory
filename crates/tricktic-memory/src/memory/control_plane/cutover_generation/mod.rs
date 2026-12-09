//! Inactive operator custody, not a serving permit or independently replicated
//! erasure ledger. Publishing this record never changes policy/restore_ready.
mod store;
mod types;
use super::cutover_roster;
pub use store::{publish, ClosedInput, Pin};
pub use types::*;
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("generation custody is unavailable or changed")]
    Changed,
    #[error("generation input is invalid")]
    Invalid,
    #[error("verified activation producers are incomplete")]
    MissingEvidence,
}
pub type Result<T> = std::result::Result<T, Error>;
impl From<cutover_roster::Error> for Error {
    fn from(_: cutover_roster::Error) -> Self {
        Self::Changed
    }
}
impl From<sqlx::Error> for Error {
    fn from(_: sqlx::Error) -> Self {
        Self::Changed
    }
}
/// No API can turn an incomplete inactive manifest into an activation permit.
/// Owner go remains the existing operational gate for future operator commands.
pub fn activation_unavailable(_: &Manifest) -> Result<()> {
    Err(Error::MissingEvidence)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(in crate::memory) use store::{publish_inner as publish_fault, Fault};
