//! D1/D3 processing copies; D2/D9/D10 retain their separately owned hooks.
use super::*;
use jobs::family::{Family, Registry};
pub const FAMILY: &str = "D3.consolidation_reflection";
pub const REGISTRATION: crate::memory::store::items::family::FamilyRegistration =
    crate::memory::store::items::family::FamilyRegistration {
        family: FAMILY,
        schema_version: 1,
        owner: "EX-CORE-17",
        hooks: &[
            "export_page",
            "export_decisions",
            "erase_batch",
            "verify_absent",
        ],
        copies: &[
            "memory_consolidation_runs.reference",
            "memory_consolidation_runs.snapshot",
            "memory_consolidation_runs.options",
            "memory_consolidation_runs.facts",
            "memory_consolidation_runs.qualities",
            "memory_consolidation_runs.embedding_space",
            "memory_consolidation_decisions.payload",
            "memory_consolidation_decisions.candidate_id",
            "memory_consolidation_decisions.target_id",
            "memory_reflection_windows",
            "memory_write_admissions.sources",
            "memory_write_candidates.payload",
            "memory_item_sources.payload",
            "memory_jobs.payload",
            "memory_provider_usage.response",
        ],
        evidence: "memory::jobs::processing::consolidation::tests",
    };
impl Consolidation {
    pub fn register_family(&self, r: &mut Registry) -> jobs::Result<()> {
        r.register(FAMILY, Arc::new(self.clone()))
    }
    /// Bounded write-decision history for the existing Health/Activity adapter.
    pub async fn decisions(
        &self,
        s: &Scope,
        f: &Fence,
        after: Option<Uuid>,
    ) -> jobs::Result<Value> {
        self.page(s, f, after, "memory.inspect", true).await
    }
    async fn page(
        &self,
        s: &Scope,
        f: &Fence,
        after: Option<Uuid>,
        capability: &str,
        decisions: bool,
    ) -> jobs::Result<Value> {
        let mut a = self.store.access(s, f, capability, false).await?;
        let query = if decisions {
            "SELECT d.id,to_jsonb(d) AS data,r.snapshot FROM memory_consolidation_decisions d JOIN memory_consolidation_runs r ON r.job_id=d.job_id WHERE d.binding_id=$1 AND d.actor_id=$2 AND ($3::uuid IS NULL OR d.id>$3) AND r.sensitivity=ANY($4) ORDER BY d.id LIMIT 51"
        } else {
            "SELECT r.job_id AS id,to_jsonb(r) AS data,r.snapshot FROM memory_consolidation_runs r WHERE r.binding_id=$1 AND r.actor_id=$2 AND ($3::uuid IS NULL OR r.job_id>$3) AND r.sensitivity=ANY($4) ORDER BY r.job_id LIMIT 51"
        };
        let mut rows = sqlx::query(query)
            .bind(s.binding_id)
            .bind(s.actor_id)
            .bind(after)
            .bind(&s.sensitivities)
            .fetch_all(&mut *a.tx)
            .await?;
        let more = rows.len() > 50;
        rows.truncate(50);
        let mut items = vec![];
        let mut last = None;
        for row in rows {
            if let Some(snapshot) = row.try_get::<Option<Value>, _>("snapshot")? {
                let snapshot: source::Snapshot = serde_json::from_value(snapshot)?;
                if !s.sensitivities.contains(&snapshot.sensitivity) {
                    return Err(jobs::Error::Denied);
                }
            }
            last = Some(row.try_get::<Uuid, _>("id")?);
            items.push(row.try_get::<Value, _>("data")?);
        }
        let snapshot = a.snapshot;
        a.commit().await?;
        Ok(
            json!({"family":FAMILY,"schema":SCHEMA,"items":items,"snapshot_revision":snapshot,"next_cursor":if more{last}else{None}}),
        )
    }
    pub async fn export_decisions(
        &self,
        s: &Scope,
        f: &Fence,
        after: Option<Uuid>,
    ) -> jobs::Result<Value> {
        self.page(s, f, after, "memory.export", true).await
    }
}
#[async_trait::async_trait]
impl Family for Consolidation {
    async fn export_page(&self, s: &Scope, f: &Fence, after: Option<Uuid>) -> jobs::Result<Value> {
        self.page(s, f, after, "memory.export", false).await
    }
    async fn export_effects(
        &self,
        s: &Scope,
        f: &Fence,
        job: Uuid,
        after: i64,
    ) -> jobs::Result<Value> {
        let mut a = self.store.access(s, f, "memory.export", false).await?;
        let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_consolidation_runs WHERE job_id=$1 AND binding_id=$2 AND actor_id=$3 AND sensitivity=ANY($4))").bind(job).bind(s.binding_id).bind(s.actor_id).bind(&s.sensitivities).fetch_one(&mut *a.tx).await?;
        if !exists {
            return Err(jobs::Error::NotFound);
        }
        let items:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(e) FROM memory_job_effects e WHERE job_id=$1 AND checkpoint>$2 ORDER BY checkpoint LIMIT 10").bind(job).bind(after).fetch_all(&mut *a.tx).await?;
        let window: Option<Value> = sqlx::query_scalar(
            "SELECT to_jsonb(w) FROM memory_reflection_windows w WHERE binding_id=$1 AND job_id=$2",
        )
        .bind(s.binding_id)
        .bind(job)
        .fetch_optional(&mut *a.tx)
        .await?;
        a.commit().await?;
        Ok(json!({"effects":items,"reflection_window":window}))
    }
    async fn export_events(
        &self,
        s: &Scope,
        f: &Fence,
        after: Option<Uuid>,
    ) -> jobs::Result<Value> {
        self.export_decisions(s, f, after).await
    }
    async fn erase_batch(&self, s: &Scope, f: &Fence, ledger: Uuid) -> jobs::Result<bool> {
        if self.verify_absent(s, f, ledger).await? {
            return Ok(true);
        }
        // Repair restored copies using only the already committed ledger.
        let mut a = self.store.access(s, f, "memory.erase", true).await?;
        sqlx::query("UPDATE memory_consolidation_runs r SET reference=NULL,snapshot=NULL,options=NULL,facts=NULL,qualities=NULL,embedding_space=NULL FROM memory_item_erasure_fences e WHERE e.binding_id=$1 AND e.job_id=$2 AND e.tenant_id=r.tenant_id AND (e.lineage_id=ANY(r.lineages) OR e.source_incarnation=ANY(r.incarnations))")
            .bind(s.binding_id).bind(ledger).execute(&mut *a.tx).await?;
        sqlx::query("UPDATE memory_consolidation_decisions d SET payload=NULL,candidate_id=NULL,target_id=NULL FROM memory_item_erasure_fences e WHERE e.binding_id=$1 AND e.job_id=$2 AND e.tenant_id=d.tenant_id AND (e.lineage_id=ANY(d.lineages) OR e.source_incarnation=ANY(d.incarnations))")
            .bind(s.binding_id).bind(ledger).execute(&mut *a.tx).await?;
        a.commit().await?;
        self.verify_absent(s, f, ledger).await
    }
    async fn verify_absent(&self, s: &Scope, f: &Fence, ledger: Uuid) -> jobs::Result<bool> {
        let mut a = self.store.access(s, f, "memory.erase", false).await?;
        let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE binding_id=$1 AND job_id=$2)").bind(s.binding_id).bind(ledger).fetch_one(&mut *a.tx).await?;
        if !exists {
            return Err(jobs::Error::NotFound);
        }
        let dirty:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_consolidation_runs r JOIN memory_item_erasure_fences f ON f.tenant_id=r.tenant_id AND (f.lineage_id=ANY(r.lineages) OR f.source_incarnation=ANY(r.incarnations)) WHERE f.binding_id=$1 AND f.job_id=$2 AND (r.reference IS NOT NULL OR r.snapshot IS NOT NULL OR r.options IS NOT NULL OR r.facts IS NOT NULL OR r.qualities IS NOT NULL OR r.embedding_space IS NOT NULL)) OR EXISTS(SELECT 1 FROM memory_consolidation_decisions d JOIN memory_item_erasure_fences f ON f.tenant_id=d.tenant_id AND (f.lineage_id=ANY(d.lineages) OR f.source_incarnation=ANY(d.incarnations)) WHERE f.binding_id=$1 AND f.job_id=$2 AND (d.payload IS NOT NULL OR d.candidate_id IS NOT NULL OR d.target_id IS NOT NULL))")
            .bind(s.binding_id).bind(ledger).fetch_one(&mut *a.tx).await?;
        a.commit().await?;
        Ok(!dirty)
    }
}
