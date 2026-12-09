//! Integration boundaries. Adapters resolve owned IDs, not universal Hub keys.
use crate::memory::jobs::{registry::Failure, Result};
use memory_protocol::{
    memory::jobs::{Reference, SourceRef},
    Uuid,
};
use serde_json::Value;
use sqlx::{Postgres, Transaction};

/// Only Context constructs this after policy/source/lease admission. Adapters
/// must deduplicate `effect_id`, bind every read to reference.scope and never log
/// content. Internal host executions suppress hooks and production feedback.
pub struct Permit<'a> {
    pub reference: &'a Reference,
    pub effect_id: Uuid,
    pub internal: bool,
}
#[async_trait::async_trait]
pub trait Model: Send + Sync {
    fn cloud(&self) -> bool;
    /// Registered generation ports extend the window; ordinary ports keep 5s.
    fn timeout(&self) -> std::time::Duration {
        std::time::Duration::from_secs(5)
    }
    async fn call(
        &self,
        permit: &Permit<'_>,
        surface: &str,
        input: &Value,
    ) -> std::result::Result<Value, Failure>;
}
#[async_trait::async_trait]
pub trait History: Send + Sync {
    async fn owned_history(
        &self,
        permit: &Permit<'_>,
        task: Uuid,
        run: Option<Uuid>,
        limit: u16,
    ) -> std::result::Result<Value, Failure>;
}
#[async_trait::async_trait]
pub trait Artifacts: Send + Sync {
    async fn read(
        &self,
        permit: &Permit<'_>,
        artifact: Uuid,
        max_bytes: u32,
    ) -> std::result::Result<Vec<u8>, Failure>;
}
#[derive(Clone, Copy)]
pub enum HostAction {
    VerifyMemoryClient,
    RefreshMemoryClient,
    ValidatePointer,
}
#[async_trait::async_trait]
pub trait Host: Send + Sync {
    async fn command(
        &self,
        permit: &Permit<'_>,
        host: Uuid,
        action: HostAction,
    ) -> std::result::Result<Value, Failure>;
}
/// A future source family must verify applicability, revision, incarnation,
/// exclusions and current source availability in this transaction. Missing
/// registration denies admission, including restored legacy payloads.
#[async_trait::async_trait]
pub trait Sources: Send + Sync {
    async fn validate(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        reference: &Reference,
        source: &SourceRef,
    ) -> Result<()>;
}
/// Configured repository adapter; never accepts a caller filesystem location.
#[async_trait::async_trait]
pub trait Repository: Send + Sync {
    async fn observe(
        &self,
        permit: &Permit<'_>,
        identity: &crate::memory::reference::Identity,
    ) -> std::result::Result<crate::memory::reference::Commits, Failure>;
    async fn page(
        &self,
        permit: &Permit<'_>,
        identity: &crate::memory::reference::Identity,
        commits: &crate::memory::reference::Commits,
        excluded: &[String],
        page: i64,
    ) -> std::result::Result<Value, Failure>;
}
#[async_trait::async_trait]
pub trait Events: Send + Sync {
    /// Non-content receipt only. Consumer deduplicates event_id; retries are safe.
    async fn publish(&self, event_id: Uuid, receipt: &Value) -> std::result::Result<(), Failure>;
}
