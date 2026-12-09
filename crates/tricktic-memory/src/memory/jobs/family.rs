//! D9 lifecycle leaf and fail-closed registration for EX-CORE-28 composition.
use super::*;
use async_trait::async_trait;
use std::collections::BTreeMap;

pub const FAMILY: &str = "D9.jobs";
pub const COPIES: &[&str] = &[
    "memory_jobs.reference",
    "memory_jobs.payload",
    "memory_jobs.request_mac",
];
#[async_trait]
pub trait Family: Send + Sync {
    async fn export_page(&self, scope: &Scope, fence: &Fence, after: Option<Uuid>)
        -> Result<Value>;
    async fn export_effects(
        &self,
        scope: &Scope,
        fence: &Fence,
        job: Uuid,
        after: i64,
    ) -> Result<Value>;
    async fn export_events(
        &self,
        scope: &Scope,
        fence: &Fence,
        after: Option<Uuid>,
    ) -> Result<Value>;
    /// Requires a previously committed erasure fence/ledger job; never accepts
    /// arbitrary client-selected lineages as permission to delete.
    async fn erase_batch(&self, scope: &Scope, fence: &Fence, ledger_job: Uuid) -> Result<bool>;
    async fn verify_absent(&self, scope: &Scope, fence: &Fence, ledger_job: Uuid) -> Result<bool>;
}
#[derive(Default)]
pub struct Registry {
    entries: BTreeMap<String, Arc<dyn Family>>,
}
impl Registry {
    pub fn register(&mut self, name: &str, port: Arc<dyn Family>) -> Result<()> {
        if self.entries.contains_key(name) {
            return Err(Error::Conflict);
        }
        self.entries.insert(name.into(), port);
        Ok(())
    }
    /// A preview/orchestrator must require the COMPLETE dependent family set.
    /// Missing/unsupported families block; they are never silently skipped.
    pub fn require(&self, names: &[&str]) -> Result<Vec<Arc<dyn Family>>> {
        names
            .iter()
            .map(|n| self.entries.get(*n).cloned().ok_or(Error::Unavailable))
            .collect()
    }
}
#[async_trait]
impl Family for Worker {
    async fn export_page(
        &self,
        scope: &Scope,
        fence: &Fence,
        after: Option<Uuid>,
    ) -> Result<Value> {
        let mut a = self
            .store
            .access(scope, fence, "memory.export", false)
            .await?;
        // Content is exportable only for the original authenticated actor and
        // current authorization. Erased/cancelled rows contain receipts only.
        let rows=sqlx::query("SELECT * FROM memory_jobs WHERE binding_id=$1 AND actor_id=$2 AND ($3::uuid IS NULL OR id>$3) ORDER BY id LIMIT 101")
            .bind(scope.binding_id).bind(scope.actor_id).bind(after).fetch_all(&mut *a.tx).await?;
        let more = rows.len() > 100;
        let mut items = Vec::new();
        let mut next = None;
        for r in rows.into_iter().take(100) {
            let id: Uuid = r.try_get("id")?;
            let reference: Option<Value> = r.try_get("reference")?;
            if let Some(v) = &reference {
                let stored: Reference = serde_json::from_value(v.clone())?;
                if stored.scope.tenant_id != scope.tenant_id
                    || stored.scope.binding_id != scope.binding_id
                    || stored.scope.actor_id != scope.actor_id
                    || stored.scope.authority_id != scope.authority_id
                    || stored.scope.upstream_project_id != scope.upstream_project_id
                {
                    return Err(Error::Denied);
                }
                // Per-source scope/sensitivity checks while the policy lock is
                // held. External families require their own export hook.
                for source in &stored.sources {
                    if source.family != "items" {
                        return Err(Error::Unavailable);
                    }
                    let row = a.stored(&source.id).await?;
                    let record: crate::memory::domain::Record =
                        serde_json::from_value(row.payload)?;
                    a.authorize_record(&record)?;
                }
            }
            items.push(serde_json::json!({"receipt":admission::receipt(&mut a,id).await?,"version":r.try_get::<i32,_>("version")?,"kind":r.try_get::<String,_>("kind")?,"reference":reference,"payload":r.try_get::<Option<Value>,_>("payload")?,"request_key":r.try_get::<Uuid,_>("request_key")?,"lineages":r.try_get::<Vec<Uuid>,_>("lineages")?,"incarnations":r.try_get::<Vec<Uuid>,_>("incarnations")?}));
            next = Some(id);
        }
        a.commit().await?;
        Ok(
            serde_json::json!({"family":FAMILY,"items":items,"next_cursor":if more {next}else{None}}),
        )
    }
    async fn export_effects(
        &self,
        scope: &Scope,
        fence: &Fence,
        job: Uuid,
        after: i64,
    ) -> Result<Value> {
        let mut a = self
            .store
            .access(scope, fence, "memory.export", false)
            .await?;
        admission::receipt(&mut a, job).await?;
        let mut rows:Vec<(i64,Uuid,String)>=sqlx::query_as("SELECT checkpoint,effect_id,state FROM memory_job_effects WHERE job_id=$1 AND checkpoint>$2 ORDER BY checkpoint LIMIT 101").bind(job).bind(after).fetch_all(&mut *a.tx).await?;
        let more = rows.len() > 100;
        rows.truncate(100);
        let next = if more { rows.last().map(|r| r.0) } else { None };
        a.commit().await?;
        Ok(serde_json::json!({"job_id":job,"effects":rows,"next_checkpoint":next}))
    }
    async fn export_events(
        &self,
        scope: &Scope,
        fence: &Fence,
        after: Option<Uuid>,
    ) -> Result<Value> {
        let mut a = self
            .store
            .access(scope, fence, "memory.export", false)
            .await?;
        let mut rows:Vec<(Uuid,Value)>=sqlx::query_as("SELECT e.event_id,to_jsonb(e) FROM memory_job_events e JOIN memory_jobs j ON j.id=e.job_id WHERE j.binding_id=$1 AND j.actor_id=$2 AND ($3::uuid IS NULL OR e.event_id>$3) AND e.created_at>=clock_timestamp()-interval '30 days' ORDER BY e.event_id LIMIT 101").bind(scope.binding_id).bind(scope.actor_id).bind(after).fetch_all(&mut *a.tx).await?;
        let more = rows.len() > 100;
        rows.truncate(100);
        let next = if more { rows.last().map(|r| r.0) } else { None };
        a.commit().await?;
        Ok(
            serde_json::json!({"events":rows.into_iter().map(|r|r.1).collect::<Vec<_>>(),"next_cursor":next}),
        )
    }
    async fn erase_batch(&self, scope: &Scope, fence: &Fence, job: Uuid) -> Result<bool> {
        let mut a = self
            .store
            .access(scope, fence, "memory.erase", true)
            .await?;
        require_ledger(&mut a, job).await?;
        sqlx::query("UPDATE memory_jobs SET state=CASE WHEN state='succeeded' THEN state ELSE 'cancelled' END,reason='policy',payload=NULL,reference=NULL,request_mac=NULL,lease=NULL,lease_until=NULL WHERE id IN (SELECT j.id FROM memory_jobs j WHERE j.binding_id=$1 AND (j.payload IS NOT NULL OR j.reference IS NOT NULL OR j.request_mac IS NOT NULL) AND EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.binding_id=j.binding_id AND f.job_id=$2 AND (f.lineage_id=ANY(j.lineages) OR f.source_incarnation=ANY(j.incarnations))) ORDER BY j.id LIMIT 100)")
            .bind(scope.binding_id).bind(job).execute(&mut *a.tx).await?;
        let absent = absent(&mut a, job).await?;
        a.commit().await?;
        Ok(absent)
    }
    async fn verify_absent(&self, scope: &Scope, fence: &Fence, job: Uuid) -> Result<bool> {
        let mut a = self
            .store
            .access(scope, fence, "memory.erase", false)
            .await?;
        require_ledger(&mut a, job).await?;
        let absent = absent(&mut a, job).await?;
        a.commit().await?;
        Ok(absent)
    }
}
async fn require_ledger(a: &mut Access, job: Uuid) -> Result<()> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE binding_id=$1 AND job_id=$2)",
    )
    .bind(a.scope.binding_id)
    .bind(job)
    .fetch_one(&mut *a.tx)
    .await?;
    if exists {
        Ok(())
    } else {
        Err(Error::NotFound)
    }
}
async fn absent(a: &mut Access, job: Uuid) -> Result<bool> {
    let dirty:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_jobs j JOIN memory_item_erasure_fences f ON f.binding_id=j.binding_id AND (f.lineage_id=ANY(j.lineages) OR f.source_incarnation=ANY(j.incarnations)) WHERE f.binding_id=$1 AND f.job_id=$2 AND (j.payload IS NOT NULL OR j.reference IS NOT NULL OR j.request_mac IS NOT NULL))").bind(a.scope.binding_id).bind(job).fetch_one(&mut *a.tx).await?;
    Ok(!dirty)
}
