//! Operator-owned desired cutover membership. No serving, credential issuance,
//! observed coverage or acknowledgement is created by publication.
//! The independently retained filesystem head is authority; SQL is a projection.
mod filesystem;
mod projection;
pub mod runtime;
mod types;
pub use filesystem::Root;
pub use projection::Roster;
pub use types::*;
#[cfg(test)]
mod tests;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("Cutover roster input is invalid.")]
    Invalid,
    #[error("Cutover roster authority is unavailable.")]
    Unavailable,
    #[error("Cutover roster operator authority is required.")]
    Denied,
    #[error("Cutover roster identity, revision or projection changed.")]
    Changed,
}
pub type Result<T> = std::result::Result<T, Error>;
impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Self::Unavailable
    }
}
impl From<sqlx::Error> for Error {
    fn from(_: sqlx::Error) -> Self {
        Self::Unavailable
    }
}
