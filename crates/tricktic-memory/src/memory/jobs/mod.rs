//! Durable memory-only work; production authority selection remains unchanged.
use crate::memory::runtime_authority::RuntimeAuthority;
use crate::memory::store::items::{Access, AuthoritySelection, ItemStore};
use memory_protocol::{
    memory::{jobs::*, Fence, Mode, Scope},
    Uuid,
};
use serde_json::Value;
use sqlx::{PgPool, Row};
use std::sync::Arc;
use time::OffsetDateTime;

mod admission;
mod daily_audits;
pub mod family;
mod gate;
mod http;
pub mod learning;
mod lifecycle;
pub mod processing;
pub mod registry;
pub mod reindex;
mod runtime;
pub mod startup;
#[cfg(test)]
mod tests;
pub use memory_protocol::memory::jobs;
pub use runtime::Context;

#[derive(Clone, Copy, Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("memory worker unavailable")]
    Unavailable,
    #[error("memory worker temporarily unavailable")]
    Transient,
    #[error("memory work invalid")]
    Invalid,
    #[error("memory work conflict")]
    Conflict,
    #[error("memory work not found")]
    NotFound,
    #[error("memory work denied by current policy")]
    Denied,
    #[error("memory queue full")]
    Backpressure,
    #[error("memory lease expired")]
    Lease,
}
impl Error {
    /// Infrastructure failures are retryable; only affirmative scope/policy
    /// refusals may scrub the durable payload.
    pub(super) fn failure(self) -> registry::Failure {
        match self {
            Self::Denied | Self::NotFound | Self::Conflict => registry::Failure::Cancelled,
            Self::Invalid => registry::Failure::Permanent,
            Self::Unavailable => registry::Failure::Unavailable,
            Self::Transient | Self::Backpressure | Self::Lease => registry::Failure::Transient,
        }
    }
}
pub type Result<T> = std::result::Result<T, Error>;
impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        // EX-228: a store error is retried as transient. Name its code and
        // constraint (never its message or values) so a retried job that
        // keeps failing shows why.
        if let Some(d) = e.as_database_error() {
            tracing::warn!(target: "memory_store_error", code = ?d.code(), constraint = ?d.constraint(), "store error retried");
        }
        Self::Transient
    }
}
impl From<serde_json::Error> for Error {
    fn from(_: serde_json::Error) -> Self {
        Self::Invalid
    }
}
impl From<crate::memory::store::items::Error> for Error {
    fn from(e: crate::memory::store::items::Error) -> Self {
        use crate::memory::store::items::Error as E;
        match e {
            E::NotFound => Self::NotFound,
            E::Denied => Self::Denied,
            E::Conflict => Self::Conflict,
            E::Invalid => Self::Invalid,
            _ => Self::Transient,
        }
    }
}
#[derive(Clone)]
pub struct Worker {
    context: RuntimeAuthority,
    enabled: bool,
    pool: PgPool,
    store: ItemStore,
    registry: Arc<registry::Registry>,
    /// EX-63: backups and data jobs; none in a worker that was not given it.
    safety: Option<Arc<crate::memory::safety::Settings>>,
    /// How long a claim or renewal holds a job. Always `LEASE` outside tests.
    lease: std::time::Duration,
    /// When this worker and its clones last ran the cleanup in `sweep`.
    swept: Arc<std::sync::Mutex<Option<std::time::Instant>>>,
}
/// Workers look for a job every half second. The cleanup reads every retained
/// job and event, so on each of those checks it kept a CPU busy finding nothing.
const SWEEP_EVERY: std::time::Duration = std::time::Duration::from_secs(60);
/// A crashed worker's job is reclaimable this long after its last renewal.
const LEASE: std::time::Duration = std::time::Duration::from_secs(30);
/// EX-228: how long storage errors may last before an in-flight call ends.
/// The 30-second lease still bounds it: a lost lease ends the call at once.
const STORAGE_GRACE: std::time::Duration = std::time::Duration::from_secs(10);
/// EX-228: tries for a step's leaf commit within one claim (0.5, 1 s apart).
const COMMIT_TRIES: u32 = 3;
impl Worker {
    /// `pool` must be the dedicated worker pool, never AppState's routing pool.
    pub fn new(pool: PgPool, selection: AuthoritySelection, registry: registry::Registry) -> Self {
        let context = RuntimeAuthority::selected(pool, selection);
        let context = if registry
            .context()
            .is_some_and(|origin| !origin.same_context(&context))
        {
            RuntimeAuthority::unavailable(context.pool().clone())
        } else {
            context
        };
        Self::compose(context, registry)
    }
    pub fn with_context(context: RuntimeAuthority, registry: registry::Registry) -> Result<Self> {
        if !context.enabled()
            || !registry
                .context()
                .is_some_and(|origin| origin.same_context(&context))
        {
            return Err(Error::Unavailable);
        }
        Ok(Self::compose(context, registry))
    }
    fn compose(context: RuntimeAuthority, registry: registry::Registry) -> Self {
        Self {
            enabled: context.enabled(),
            store: context.store(),
            pool: context.pool().clone(),
            context,
            registry: Arc::new(registry),
            safety: None,
            lease: LEASE,
            swept: Arc::default(),
        }
    }
    /// For tests whose subject is not lease expiry: a lease no host load can
    /// outlast, instead of a race against the 30 second production lease.
    #[cfg(test)]
    pub(crate) fn with_lease(mut self, lease: std::time::Duration) -> Self {
        self.lease = lease;
        self
    }
    /// The backup directory, databases and custody this worker uses.
    pub fn with_safety(mut self, settings: crate::memory::safety::Settings) -> Self {
        self.safety = Some(Arc::new(settings));
        self
    }
}
pub struct Claim {
    pub id: Uuid,
    pub token: Uuid,
    pub checkpoint: i64,
    pub attempt: i32,
    submission: Submission,
}
