//! D5 lifecycle hooks; EX-CORE-28 composes the durable ledger/confirmation flow.
use super::*;
use crate::memory::jobs::family::{Family, Registry};
pub const FAMILY: &str = "D5.references";
pub const REGISTRATION: crate::memory::store::items::family::FamilyRegistration =
    crate::memory::store::items::family::FamilyRegistration {
        family: FAMILY,
        schema_version: 1,
        owner: "EX-CORE-19",
        hooks: &[
            "enumerate",
            "export_page",
            "preview_erasure",
            "fence",
            "erase_batch",
            "verify_absent",
            "apply_restore_ledger",
        ],
        copies: &[
            "memory_reference_sources.identity",
            "memory_reference_snapshots",
            "memory_reference_entries",
            "memory_reference_staging",
            "memory_metrix_reference_history",
            "memory_metrix_reference_history_imports",
            "D9.jobs.payload",
        ],
        evidence: "memory::reference::tests",
    };
pub(crate) const VISIBLE:&str="FROM memory_reference_snapshots p JOIN memory_reference_sources s ON s.id=p.source_id WHERE s.binding_id=$1 AND s.tenant_id=$2 AND s.repository_id=$3 AND s.sensitivity=ANY($4) AND NOT s.excluded AND p.source_revision=s.revision AND p.sections IS NOT NULL AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=s.tenant_id AND (f.lineage_id=p.lineage OR f.source_incarnation=p.incarnation OR f.lineage_id=s.lineage OR f.source_incarnation=s.incarnation))";
impl References {
    pub fn register_family(&self, r: &mut Registry) -> jobs::Result<()> {
        r.register(FAMILY, Arc::new(self.clone()))
    }
    /// Revision-bound preview evidence only. No deletion authorization is inferred.
    pub async fn enumerate(&self, s: &Scope, f: &Fence) -> Result<Value> {
        let mut a = self.store.access(s, f, "memory.erase", false).await?;
        let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('source_id',s.id,'lineage',s.lineage,'incarnation',s.incarnation,'revision',s.revision,'snapshots',(SELECT count(*) FROM memory_reference_snapshots p WHERE p.source_id=s.id),'entries',(SELECT count(*) FROM memory_reference_entries e JOIN memory_reference_snapshots p ON p.id=e.snapshot_id WHERE p.source_id=s.id)) FROM memory_reference_sources s WHERE s.binding_id=$1 AND s.tenant_id=$2 AND s.repository_id=$3 AND s.sensitivity=ANY($4)")
            .bind(s.binding_id).bind(s.tenant_id).bind(s.repository_id).bind(&s.sensitivities).fetch_all(&mut *a.tx).await?;
        let v = json!({"family":FAMILY,"snapshot_revision":a.snapshot,"deletion_watermark":f.deletion_watermark,"sources":rows,"external_exclusions":["original_git_repository","original_board","independent_transcripts"]});
        a.commit().await?;
        Ok(v)
    }
    pub async fn export_entries(
        &self,
        s: &Scope,
        f: &Fence,
        snapshot: Uuid,
        revision: i64,
        after: Option<&str>,
    ) -> Result<Value> {
        let mut a = self.store.access(s, f, "memory.export", false).await?;
        if a.snapshot != revision {
            return Err(Error::Expired);
        }
        let visible: bool =
            sqlx::query_scalar(&format!("SELECT EXISTS(SELECT 1 {VISIBLE} AND p.id=$5)"))
                .bind(s.binding_id)
                .bind(s.tenant_id)
                .bind(s.repository_id)
                .bind(&s.sensitivities)
                .bind(snapshot)
                .fetch_one(&mut *a.tx)
                .await?;
        if !visible {
            return Err(Error::NotFound);
        }
        let rows=sqlx::query("SELECT kind || ':' || key AS cursor,payload FROM memory_reference_entries WHERE snapshot_id=$1 AND ($2::text IS NULL OR kind || ':' || key>$2) ORDER BY kind || ':' || key LIMIT 51")
            .bind(snapshot).bind(after).fetch_all(&mut *a.tx).await?;
        let more = rows.len() > 50;
        let mut last = None;
        let mut entries = vec![];
        for row in rows.into_iter().take(50) {
            last = Some(row.try_get::<String, _>("cursor")?);
            entries.push(row.try_get::<Value, _>("payload")?);
        }
        a.commit().await?;
        Ok(
            json!({"snapshot_id":snapshot,"snapshot_revision":revision,"entries":entries,"next_cursor":if more{last}else{None}}),
        )
    }
    pub async fn apply_restore_ledger(
        &self,
        s: &Scope,
        f: &Fence,
        trusted_head: i64,
    ) -> jobs::Result<()> {
        if trusted_head != f.deletion_watermark {
            return Err(jobs::Error::Conflict);
        }
        let mut a = self.store.access(s, f, "memory.erase", false).await?;
        let jobs:Vec<Uuid>=sqlx::query_scalar("SELECT DISTINCT job_id FROM memory_item_erasure_fences WHERE tenant_id=$1 AND binding_id=$2 AND ledger_seq<=$3 ORDER BY job_id")
            .bind(s.tenant_id).bind(s.binding_id).bind(trusted_head).fetch_all(&mut *a.tx).await?;
        a.commit().await?;
        for job in jobs {
            let mut complete = false;
            for _ in 0..1000 {
                if self.erase_batch(s, f, job).await? {
                    complete = true;
                    break;
                }
            }
            if !complete {
                return Err(jobs::Error::Unavailable);
            }
        }
        // This leaf does not open the global read barrier. All families must verify.
        Ok(())
    }
}
#[async_trait::async_trait]
impl Family for References {
    async fn export_page(&self, s: &Scope, f: &Fence, after: Option<Uuid>) -> jobs::Result<Value> {
        let mut a = self.store.access(s, f, "memory.export", false).await?;
        let rows=sqlx::query(&format!("SELECT p.id,jsonb_build_object('snapshot_id',p.id,'identity',s.identity,'commits',p.commits,'sections',p.sections,'coverage',p.coverage,'source_revision',p.source_revision,'incarnation',p.incarnation,'lineage',p.lineage,'indexed_at',p.indexed_at,'published',p.published,'publication_state',CASE WHEN p.published THEN 'published' WHEN EXISTS(SELECT 1 FROM memory_reference_staging st WHERE st.snapshot_id=p.id) THEN 'staging' ELSE 'historical' END,'deletion_watermark',p.deletion_watermark) AS payload {VISIBLE} AND ($5::uuid IS NULL OR p.id>$5) ORDER BY p.id LIMIT 51"))
            .bind(s.binding_id).bind(s.tenant_id).bind(s.repository_id).bind(&s.sensitivities).bind(after).fetch_all(&mut *a.tx).await?;
        let more = rows.len() > 50;
        let mut last = None;
        let mut snapshots = vec![];
        for row in rows.into_iter().take(50) {
            last = Some(row.try_get::<Uuid, _>("id")?);
            snapshots.push(row.try_get::<Value, _>("payload")?);
        }
        let result = json!({"family":FAMILY,"schema":SCHEMA,"snapshots":snapshots,"snapshot_revision":a.snapshot,"next_cursor":if more{last}else{None},"entries_hook":"export_entries","external_exclusions":["original_git_repository","original_board"]});
        a.commit().await?;
        Ok(result)
    }
    async fn export_effects(
        &self,
        s: &Scope,
        f: &Fence,
        job: Uuid,
        after: i64,
    ) -> jobs::Result<Value> {
        if after != 0 {
            return Err(jobs::Error::Invalid);
        }
        self.export_entries(s, f, job, self.current_revision(s, f).await?, None)
            .await
            .map_err(Into::into)
    }
    async fn export_events(
        &self,
        s: &Scope,
        f: &Fence,
        after: Option<Uuid>,
    ) -> jobs::Result<Value> {
        self.export_page(s, f, after).await
    }
    async fn erase_batch(&self, s: &Scope, f: &Fence, job: Uuid) -> jobs::Result<bool> {
        let mut a = self.store.access(s, f, "memory.erase", true).await?;
        let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE binding_id=$1 AND tenant_id=$2 AND job_id=$3)").bind(s.binding_id).bind(s.tenant_id).bind(job).fetch_one(&mut *a.tx).await?;
        if !exists {
            return Err(jobs::Error::Denied);
        }
        let ids:Vec<Uuid>=sqlx::query_scalar("SELECT p.id FROM memory_reference_snapshots p JOIN memory_reference_sources s ON s.id=p.source_id WHERE s.binding_id=$1 AND s.tenant_id=$2 AND EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=s.tenant_id AND f.job_id=$3 AND (f.lineage_id=p.lineage OR f.source_incarnation=p.incarnation OR f.lineage_id=s.lineage OR f.source_incarnation=s.incarnation)) AND (p.sections IS NOT NULL OR EXISTS(SELECT 1 FROM memory_reference_entries e WHERE e.snapshot_id=p.id)) ORDER BY p.id LIMIT 10")
            .bind(s.binding_id).bind(s.tenant_id).bind(job).fetch_all(&mut *a.tx).await?;
        sqlx::query("DELETE FROM memory_reference_entries WHERE (snapshot_id,kind,key) IN (SELECT snapshot_id,kind,key FROM memory_reference_entries WHERE snapshot_id=ANY($1) ORDER BY snapshot_id,kind,key LIMIT 100)").bind(&ids).execute(&mut *a.tx).await?;
        sqlx::query("UPDATE memory_reference_snapshots p SET commits='{}',sections=NULL,coverage=NULL,published=false WHERE id=ANY($1) AND NOT EXISTS(SELECT 1 FROM memory_reference_entries e WHERE e.snapshot_id=p.id)").bind(&ids).execute(&mut *a.tx).await?;
        sqlx::query("DELETE FROM memory_reference_staging WHERE snapshot_id=ANY($1) AND snapshot_id IN (SELECT id FROM memory_reference_snapshots WHERE sections IS NULL)").bind(&ids).execute(&mut *a.tx).await?;
        sqlx::query("UPDATE memory_reference_sources s SET identity=NULL,observed=NULL,observed_at=NULL,observed_available=false,excluded=true,excluded_paths='{}' WHERE s.binding_id=$1 AND s.tenant_id=$2 AND EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=s.tenant_id AND f.job_id=$3 AND (f.lineage_id=s.lineage OR f.source_incarnation=s.incarnation))").bind(s.binding_id).bind(s.tenant_id).bind(job).execute(&mut *a.tx).await?;
        legacy::erase(&mut a, job).await?;
        a.commit().await?;
        self.verify_absent(s, f, job).await
    }
    async fn verify_absent(&self, s: &Scope, f: &Fence, job: Uuid) -> jobs::Result<bool> {
        let mut a = self.store.access(s, f, "memory.erase", false).await?;
        let (exists,remaining):(bool,bool)=sqlx::query_as("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE binding_id=$1 AND tenant_id=$2 AND job_id=$3),EXISTS(SELECT 1 FROM memory_reference_sources s WHERE s.binding_id=$1 AND s.tenant_id=$2 AND EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=s.tenant_id AND f.job_id=$3 AND (f.lineage_id=s.lineage OR f.source_incarnation=s.incarnation)) AND (s.identity IS NOT NULL OR s.observed IS NOT NULL OR EXISTS(SELECT 1 FROM memory_reference_snapshots p WHERE p.source_id=s.id AND (p.sections IS NOT NULL OR EXISTS(SELECT 1 FROM memory_reference_entries e WHERE e.snapshot_id=p.id)))))")
            .bind(s.binding_id).bind(s.tenant_id).bind(job).fetch_one(&mut *a.tx).await?;
        let legacy_absent = legacy::absent(&mut a, job).await?;
        a.commit().await?;
        Ok(exists && !remaining && legacy_absent)
    }
}
