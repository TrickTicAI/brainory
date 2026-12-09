//! EX-63: data safety. Backups of the memory database with restores proven
//! in a disposable database, and the owner's reviewed export and erase.
//!
//! The service records requests; the worker does the work. Nothing here runs
//! against a database the process was not configured with, and a restore is
//! only ever into a new database this module creates and drops itself.
use crate::memory::providers::credentials::Custody;
use std::{path::PathBuf, sync::Arc};

pub mod backups;
pub mod data;
mod dump;
#[cfg(test)]
mod tests;
mod webdav;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("data safety unavailable")]
    Unavailable,
    #[error("data safety request invalid: {0}")]
    Invalid(&'static str),
    #[error("data safety state changed: {0}")]
    Conflict(&'static str),
    #[error("data safety resource not found")]
    NotFound,
    #[error("data safety denied")]
    Denied,
    #[error("data safety refused: {0}")]
    Forbidden(&'static str),
    #[error("data safety resource gone: {0}")]
    Gone(&'static str),
    #[error("data safety is not configured: {0}")]
    Unconfigured(&'static str),
}
pub type Result<T> = std::result::Result<T, Error>;
impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        if e.as_database_error()
            .is_some_and(|d| d.is_unique_violation() || d.code().as_deref() == Some("40001"))
        {
            Self::Conflict("revision_conflict")
        } else {
            Self::Unavailable
        }
    }
}
impl From<serde_json::Error> for Error {
    fn from(_: serde_json::Error) -> Self {
        Self::Invalid("invalid_request")
    }
}
impl From<crate::memory::store::items::Error> for Error {
    fn from(e: crate::memory::store::items::Error) -> Self {
        use crate::memory::store::items::Error as E;
        match e {
            E::NotFound => Self::NotFound,
            E::Denied => Self::Denied,
            E::Conflict | E::Expired => Self::Conflict("policy_changed"),
            E::Invalid => Self::Invalid("invalid_request"),
            E::SecretProhibited => Self::Invalid("secret_prohibited"),
            E::Incomplete => Self::Conflict("family_incomplete"),
            E::Unavailable
            | E::Timeout
            | E::ProviderTimeout
            | E::ProviderUnavailable
            | E::RateLimited
            | E::Internal => Self::Unavailable,
        }
    }
}

/// Process configuration, read once at start. The same variable names as the
/// operator script (`scripts/dev/memory-backup.py`) so one private
/// environment file configures both.
#[derive(Clone)]
pub struct Settings {
    /// Where archives are written: `TRICKTIC_MEMORY_BACKUP_DIRECTORY`, else the
    /// directory the installed backup timer uses.
    pub directory: PathBuf,
    /// The read-only role pg_dump uses: `TRICKTIC_MEMORY_BACKUP_DATABASE_URL`,
    /// else the worker's own database.
    pub database_url: Option<String>,
    /// A server where a disposable proof database may be created:
    /// `TRICKTIC_MEMORY_RESTORE_DATABASE_URL`, else the backup database's.
    pub restore_url: Option<String>,
    /// `TRICKTIC_MEMORY_PG_BIN`: the directory holding pg_dump and pg_restore,
    /// else PATH.
    pub tools: Option<PathBuf>,
    /// Seals and opens the offsite app password; the model-key custody.
    pub custody: Option<Arc<Custody>>,
    /// Tests only: a plain-HTTP WebDAV server on the loopback interface.
    pub(crate) loopback_http: bool,
}
impl Settings {
    pub fn from_env(worker_database_url: Option<&str>, custody: Option<Arc<Custody>>) -> Self {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        let directory = var("TRICKTIC_MEMORY_BACKUP_DIRECTORY")
            .map(PathBuf::from)
            .unwrap_or_else(default_directory);
        let database_url =
            var("TRICKTIC_MEMORY_BACKUP_DATABASE_URL").or(worker_database_url.map(str::to_owned));
        Self {
            directory,
            restore_url: var("TRICKTIC_MEMORY_RESTORE_DATABASE_URL").or(database_url.clone()),
            database_url,
            tools: var("TRICKTIC_MEMORY_PG_BIN").map(PathBuf::from),
            custody,
            loopback_http: false,
        }
    }
}
impl Settings {
    /// A folder and nothing else: no database is dumped or restored.
    pub fn local(directory: PathBuf, custody: Option<Arc<Custody>>) -> Self {
        Self {
            directory,
            database_url: None,
            restore_url: None,
            tools: None,
            custody,
            loopback_http: false,
        }
    }
}
/// `$XDG_STATE_HOME/tricktic-memory-backups`, as the installed timer writes.
/// Test builds never default to the owner's real folder.
#[cfg(test)]
fn default_directory() -> PathBuf {
    std::env::temp_dir().join(format!(
        "tricktic-memory-backups-test-{}",
        std::process::id()
    ))
}
#[cfg(not(test))]
fn default_directory() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| PathBuf::from("/var/lib"))
        .join("tricktic-memory-backups")
}

/// Lowercase hex SHA-256.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(bytes))
}
