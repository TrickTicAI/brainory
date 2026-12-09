//! Owned lifecycle adapter for EX-CORE-28; no duplicate prompt/response store.
use super::*;
use crate::memory::jobs::{self, family::Family};
use memory_protocol::{
    memory::{Fence, Scope},
    Uuid,
};
pub const FAMILIES: &[&str] = &[jobs::family::FAMILY, "D10.providers"];
pub const OWNED_COPIES: &[(&str, &str)] = &[
    (jobs::family::FAMILY, "memory_jobs.payload"),
    (jobs::family::FAMILY, "memory_jobs.reference"),
    (jobs::family::FAMILY, "memory_jobs.request_mac"),
    ("D10.providers", "memory_provider_usage.response"),
    ("D10.providers", "memory_provider_usage.request_mac"),
];
impl Providers {
    /// Register D10 once; composition registers the existing D9 worker alongside
    /// it and requires FAMILIES before any lifecycle operation or activation.
    pub fn register_generation_family(
        &self,
        registry: &mut jobs::family::Registry,
    ) -> jobs::Result<()> {
        registry.register("D10.providers", Arc::new(Artifacts(self.clone())))
    }
}
struct Artifacts(Providers);
#[async_trait::async_trait]
impl Family for Artifacts {
    async fn export_page(&self, s: &Scope, f: &Fence, after: Option<Uuid>) -> jobs::Result<Value> {
        self.0.export_page(s, f, after).await.map_err(error)
    }
    async fn export_effects(
        &self,
        s: &Scope,
        f: &Fence,
        job: Uuid,
        after: i64,
    ) -> jobs::Result<Value> {
        let mut a = self.0.store.access(s, f, "memory.export", false).await?;
        let owned: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_jobs WHERE id=$1 AND binding_id=$2 AND actor_id=$3)")
            .bind(job).bind(s.binding_id).bind(s.actor_id).fetch_one(&mut *a.tx).await?;
        if !owned {
            return Err(jobs::Error::NotFound);
        }
        let mut rows: Vec<(i64, Value)> = sqlx::query_as("SELECT e.checkpoint,jsonb_build_object('effect_id',u.id,'generation_mode',u.generation_mode,'surface',u.surface,'state',u.state,'cost',u.cost,'external_retention',u.external_retention) FROM memory_provider_usage u JOIN memory_job_effects e ON e.effect_id=u.id WHERE u.tenant_id=$1 AND u.binding_id=$2 AND e.job_id=$3 AND e.checkpoint>$4 ORDER BY e.checkpoint LIMIT 101")
            .bind(s.tenant_id).bind(s.binding_id).bind(job).bind(after).fetch_all(&mut *a.tx).await?;
        let next = if rows.len() > 100 {
            rows.get(99).map(|r| r.0)
        } else {
            None
        };
        rows.truncate(100);
        a.commit().await?;
        Ok(
            json!({"job_id":job,"effects":rows.into_iter().map(|r|r.1).collect::<Vec<_>>(),"next_checkpoint":next}),
        )
    }
    async fn export_events(
        &self,
        s: &Scope,
        f: &Fence,
        after: Option<Uuid>,
    ) -> jobs::Result<Value> {
        let cursor = after.map(|v| v.to_string());
        self.0
            .export_configuration_page(s, f, "history", cursor.as_deref())
            .await
            .map_err(error)
    }
    async fn erase_batch(&self, s: &Scope, f: &Fence, ledger: Uuid) -> jobs::Result<bool> {
        self.0.erase_batch(s, f, ledger).await.map_err(error)
    }
    async fn verify_absent(&self, s: &Scope, f: &Fence, ledger: Uuid) -> jobs::Result<bool> {
        self.0.verify_absent(s, f, ledger).await.map_err(error)
    }
}
fn error(e: Error) -> jobs::Error {
    match e {
        Error::Denied => jobs::Error::Denied,
        Error::NotFound => jobs::Error::NotFound,
        Error::Conflict => jobs::Error::Conflict,
        Error::Invalid => jobs::Error::Invalid,
        _ => jobs::Error::Unavailable,
    }
}
// No raw prompt logs, CLI homes, response files, detached calls or model weights.
// Prompt evidence is the worker payload. System prompts contain no owner data.
// Durable jobs/effects and content-free accounting retain history after erasure.
