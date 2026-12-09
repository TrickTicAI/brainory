//! Inactive independent-ledger coordination. No production ledger/store adapter
//! or serving activation is installed by this module.
//!
//! The ports are server-internal capabilities, never HTTP request DTOs. A real
//! ledger adapter must authenticate its separately provisioned authority, keep
//! data outside restorable memory snapshots, durably replicate successful
//! appends, and protect its latest head against rollback. Hash consistency alone
//! cannot establish that operational trust. The store adapter must use the
//! existing scope/grant/policy/erasure checks and atomic transactions.
//!
//! Prepared but not finalized intents deliberately block recovery. Cancellation
//! or timeout never proves an append/transaction did not happen. The exact same
//! intent can be retried, but revoked grants, expired previews or changed fences
//! may prevent completion indefinitely. Such cases require a separately designed,
//! independently authenticated no-effect resolution/operational repair; this
//! module supplies none. No abandonment or fence-removal operation is exposed.
use std::{sync::Arc, time::Duration};

mod intent;
mod ledger;
pub mod local_families;
mod restore;
pub mod store;
mod types;
pub use types::*;
#[cfg(test)]
mod tests;

pub const MAX_RECORDS: usize = 4096;
pub const PAGE_SIZE: usize = 64;
const DEADLINE: Duration = Duration::from_secs(20);

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("independent ledger unavailable")]
    Unavailable,
    #[error("independent ledger integrity or identity mismatch")]
    Integrity,
    #[error("independent ledger rolled back")]
    Rollback,
    #[error("independent ledger or recovery context changed")]
    Changed,
    #[error("deletion outcome unresolved")]
    Ambiguous,
    #[error("recovery family closure incomplete")]
    Incomplete,
    #[error("recovery input invalid")]
    Invalid,
    #[error("recovery bound exceeded")]
    Bound,
    #[error("deletion authority denied")]
    Denied,
}
pub type Result<T> = std::result::Result<T, Error>;

#[async_trait::async_trait]
pub trait IndependentLedger: Send + Sync {
    /// Independently authenticated current head, never inferred from a backup
    /// or echoed from a supplied request. Unavailable/stale authority is error.
    async fn head(&self) -> Result<Head>;
    /// Immutable records strictly after `after`, up to limit, at the exact head.
    /// Decode with a 32 KiB per-record limit before allocating vectors. Returning
    /// a partial final page is allowed; missing records and extra rows are not.
    async fn page(&self, head: &Head, after: u64, limit: usize) -> Result<Vec<Entry>>;
    /// Compare-and-append. Success means durable independent replication, not
    /// enqueue. A lost reply is ambiguous even if the caller cancels this future.
    /// Requests sharing an identity cannot create different prepared intents.
    async fn append(&self, expected: &Head, event: Event) -> Result<Head>;
}

#[async_trait::async_trait]
pub trait RecoveryStore: Send + Sync {
    /// Authenticate the operator and resolve a current, finite confirmed preview
    /// without trusting supplied selector authority. This must not mutate data.
    async fn authorize(&self, intent: &Intent) -> Result<()>;
    /// Authenticate current receipt access, including after an earlier fence
    /// advanced. Same request with different content/actor/grant is an error.
    async fn receipt(&self, intent: &Intent) -> Result<Option<LocalReceipt>>;
    /// Atomically recheck the confirmed preview and current grants, commit local
    /// intent + selector/lineage fence + receipt. Acceptance is not acknowledged
    /// until the independent Committed entry also becomes durable. Under the same
    /// transaction locks, deduplicate the exact intent AND prepared head before
    /// applying effects: concurrent retries can both have observed no receipt.
    /// An existing exact receipt requires current receipt-access authorization,
    /// not reapplying its now-advanced admission fence; mismatches must fail.
    /// Never overwrite a receipt or advance the deletion fence twice.
    async fn commit(&self, intent: &Intent, prepared: &Head) -> Result<LocalReceipt>;
    /// Resolve authenticated, closed restore state and complete required family
    /// membership from trusted server configuration, not a caller's family list.
    async fn context(&self) -> Result<Context>;
    /// Idempotent replay of a verified committed independent intent. Preserve
    /// identity, one writer, closed barrier and existing immutable fence rules.
    /// Only the deletion watermark may advance here; retain the applied ledger
    /// checkpoint until checkpoint() runs after complete family verification.
    async fn replay(&self, intent: &Intent, prepared: &Head) -> Result<()>;
    /// Reconcile and verify this family's complete copied/derived/managed
    /// closure at the exact context/head. No empty default registration passes.
    async fn verify_family(&self, family: &str, context: &Context, head: &Head) -> Result<Closure>;
    /// Store the verified applied checkpoint under the same context locks. This
    /// must NEVER open restore_ready, enable a producer, or authorize serving.
    async fn checkpoint(&self, context: &Context, head: &Head) -> Result<()>;
}

pub struct Coordinator {
    ledger: Arc<dyn IndependentLedger>,
    store: Arc<dyn RecoveryStore>,
    trust: Trust,
}
impl Coordinator {
    /// Trust must come from private deployment configuration/independent
    /// recovery authority, never deserialized caller or restored DB assertions.
    pub fn new(
        ledger: Arc<dyn IndependentLedger>,
        store: Arc<dyn RecoveryStore>,
        trust: Trust,
    ) -> Result<Self> {
        trust.validate()?;
        Ok(Self {
            ledger,
            store,
            trust,
        })
    }
}
