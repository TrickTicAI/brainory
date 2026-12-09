//! D7-owned historical copies. No label enters native feedback eligibility.
use super::*;
use crate::memory::store::items::Access;

impl Evidence {
    /// Bounded owner export; legacy free-form notes require sensitive clearance
    /// in addition to the underlying item's class. Not a published HTTP seam.
    pub async fn export_metrix_feedback(
        &self,
        s: &Scope,
        f: &Fence,
        snapshot: i64,
        after: Option<Uuid>,
    ) -> jobs::Result<Value> {
        if self.operational {
            return Err(jobs::Error::Unavailable);
        }
        let mut a = self.store.access(s, f, "memory.export", false).await?;
        if a.snapshot != snapshot {
            return Err(jobs::Error::Conflict);
        }
        sqlx::query("SET LOCAL statement_timeout='2000ms'")
            .execute(&mut *a.tx)
            .await?;
        let mut rows = vec![];
        let mut next = None;
        if s.sensitivities.iter().any(|v| v == "sensitive") {
            let ids:Vec<Uuid>=sqlx::query_scalar("SELECT native_id FROM memory_metrix_feedback_history h WHERE binding_id=$1 AND tenant_id=$2 AND payload IS NOT NULL AND sensitivity=ANY($3) AND ($4::uuid IS NULL OR native_id>$4) AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=h.tenant_id AND (f.lineage_id=ANY(h.lineages) OR f.source_incarnation=ANY(h.incarnations))) ORDER BY native_id LIMIT 2")
                .bind(s.binding_id).bind(s.tenant_id).bind(&s.sensitivities).bind(after).fetch_all(&mut *a.tx).await?;
            if let Some(id) = ids.first() {
                let payload:Value=sqlx::query_scalar("SELECT payload FROM memory_metrix_feedback_history WHERE binding_id=$1 AND native_id=$2")
                    .bind(s.binding_id).bind(id).fetch_one(&mut *a.tx).await?;
                rows.push(payload);
                if ids.len() > 1 {
                    next = Some(*id);
                }
            }
        }
        a.commit().await?;
        Ok(
            json!({"family":"D7.quality","schema":"tricktic.memory.metrix_feedback_history.v1","rows":rows,"next_cursor":next,"snapshot_revision":snapshot,"learning_eligible":false}),
        )
    }
}
pub(super) async fn absent(a: &mut Access, job: Uuid) -> jobs::Result<bool> {
    Ok(sqlx::query_scalar("SELECT NOT EXISTS(SELECT 1 FROM memory_metrix_feedback_history h JOIN memory_item_erasure_fences f ON f.tenant_id=h.tenant_id AND (f.lineage_id=ANY(h.lineages) OR f.source_incarnation=ANY(h.incarnations)) WHERE f.tenant_id=$1 AND f.binding_id=$2 AND f.job_id=$3 AND (h.payload IS NOT NULL OR h.sha256 IS NOT NULL OR h.projection_sha256 IS NOT NULL))")
        .bind(a.scope.tenant_id).bind(a.scope.binding_id).bind(job).fetch_one(&mut *a.tx).await?)
}
pub(super) async fn erase(a: &mut Access, job: Uuid) -> jobs::Result<bool> {
    sqlx::query("UPDATE memory_metrix_feedback_imports SET manifest='{\"invalidated\":true}'::jsonb,completed=false WHERE binding_id IN(SELECT h.binding_id FROM memory_metrix_feedback_history h JOIN memory_item_erasure_fences f ON f.tenant_id=h.tenant_id AND (f.lineage_id=ANY(h.lineages) OR f.source_incarnation=ANY(h.incarnations)) WHERE f.tenant_id=$1 AND f.binding_id=$2 AND f.job_id=$3)")
        .bind(a.scope.tenant_id).bind(a.scope.binding_id).bind(job).execute(&mut *a.tx).await?;
    sqlx::query("UPDATE memory_metrix_feedback_history SET payload=NULL,sha256=NULL,projection_sha256=NULL WHERE (binding_id,native_id) IN(SELECT h.binding_id,h.native_id FROM memory_metrix_feedback_history h JOIN memory_item_erasure_fences f ON f.tenant_id=h.tenant_id AND (f.lineage_id=ANY(h.lineages) OR f.source_incarnation=ANY(h.incarnations)) WHERE f.tenant_id=$1 AND f.binding_id=$2 AND f.job_id=$3 AND h.payload IS NOT NULL ORDER BY h.binding_id,h.native_id LIMIT 100)")
        .bind(a.scope.tenant_id).bind(a.scope.binding_id).bind(job).execute(&mut *a.tx).await?;
    absent(a, job).await
}
