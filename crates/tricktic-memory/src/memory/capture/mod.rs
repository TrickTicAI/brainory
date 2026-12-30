//! D3 handoff authority. Only isolated adapters select this implementation.
//! Capture produces episodic evidence; it never promotes narration or feedback.
use crate::memory::{
    domain::Observation,
    store::items::{once_more_after_deadlock, Error, ItemStore, Result},
};
use memory_protocol::{
    memory::{capture::*, Fence, Mode, Scope},
    Uuid,
};
use serde_json::{json, Value};
use sqlx::Row;
use time::OffsetDateTime;
mod admission;
pub(in crate::memory) mod attested;
pub mod business;
pub mod family;
mod handoff;
mod http;
#[cfg(test)]
mod tests;
pub(crate) mod worker;

/// EX-202: the largest handoff summary. A summary carries one part of a
/// session's conversation, which the client cuts at 32,000 bytes, for one
/// Writer call. It was 4,800 bytes of keyword-picked lines before.
pub const SUMMARY_BYTES: usize = 32_768;

/// Existing observation columns preserve old coding wire payloads. Business
/// payloads use the explicit applicability discriminant, never fake Git IDs.
pub(in crate::memory) fn applicability(
    value: Value,
) -> Result<crate::memory::domain::Applicability> {
    if value.get("kind").is_some() {
        let app = serde_json::from_value(value)?;
        if !matches!(
            app,
            crate::memory::domain::Applicability::BusinessContext { .. }
        ) {
            return Err(Error::Invalid);
        }
        Ok(app)
    } else {
        Ok(crate::memory::domain::Applicability::Workspace {
            observation: serde_json::from_value(value)?,
        })
    }
}

/// The repository a capture observation must name for this binding. A global
/// binding has none: its sessions (EX-08 front door) name the nil repository,
/// which no project binding can hold.
pub(in crate::memory) fn capture_repository(scope: &Scope) -> Option<Uuid> {
    match (scope.repository_id, scope.scope_type.as_str()) {
        (Some(id), _) => Some(id),
        (None, "global_user") => Some(Uuid::nil()),
        _ => None,
    }
}

#[derive(Clone)]
pub struct Capture {
    pub store: ItemStore,
}
/// Supplied by an authenticated host adapter, NOT a hook request or actor label.
/// Registration deliberately has no browser/agent dispatch route. EX-CORE-14
/// connects enrollment to this seam; isolated fixtures supply the attestation.
pub use memory_protocol::memory::integration::AttestedSource;
impl Capture {
    pub fn new(store: ItemStore) -> Self {
        Self { store }
    }
    pub async fn register_attested(
        &self,
        scope: &Scope,
        fence: &Fence,
        source: AttestedSource,
    ) -> Result<Uuid> {
        attested::validate_source(scope, &source)?;
        once_more_after_deadlock(|| async {
            let mut a = self.store.access(scope, fence, "remember", false).await?;
            let id = attested::register_admitted(&mut a, source.clone()).await?;
            a.commit().await?;
            Ok(id)
        })
        .await
    }
    /// EX-08: a session whose memories apply to the whole binding (project or
    /// global) rather than to one workspace, as Metrix capture did. For a
    /// client that captures without workspace identity (the Metrix front door).
    pub async fn register_binding_wide(
        &self,
        scope: &Scope,
        fence: &Fence,
        source: AttestedSource,
    ) -> Result<Uuid> {
        attested::validate_source(scope, &source)?;
        let mut a = self.store.access(scope, fence, "remember", false).await?;
        let id = attested::register_admitted(&mut a, source).await?;
        sqlx::query("UPDATE memory_capture_sources SET binding_wide=true WHERE id=$1 AND binding_id=$2 AND NOT binding_wide")
            .bind(id)
            .bind(scope.binding_id)
            .execute(&mut *a.tx)
            .await?;
        a.commit().await?;
        Ok(id)
    }
    /// Monotonic attested revision; previous handoffs retain their observation.
    pub async fn observe_attested(
        &self,
        scope: &Scope,
        fence: &Fence,
        source: Uuid,
        observation: Observation,
    ) -> Result<()> {
        let mut a = self.store.access(scope, fence, "remember", false).await?;
        attested::observe_admitted(&mut a, source, observation).await?;
        a.commit().await
    }
}
