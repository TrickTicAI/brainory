//! Concrete copy registration consumed by EX-CORE-12/28. No retained query text.
use super::*;
use crate::memory::store::items::family::FamilyRegistration;
pub const REGISTRATION: FamilyRegistration = FamilyRegistration {
    family: "D1.retrieval_derived",
    schema_version: 1,
    owner: "EX-CORE-11",
    hooks: &[
        "enumerate_derived",
        "export_derived",
        "export_receipts",
        "invalidate",
        "verify_derived_absent",
    ],
    copies: &[
        "memory_retrieval_cache.selection",
        "memory_retrieval_vectors.embedding",
        "memory_search_documents.document",
        "memory_retrieval_receipts.selection",
    ],
    evidence: "memory::retrieval::tests",
};
impl Retrieval {
    pub async fn enumerate_derived(&self, scope: &Scope, fence: &Fence) -> Result<Value> {
        let mut a = self
            .store
            .access(scope, fence, "memory.export", false)
            .await?;
        let vectors:i64=sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_vectors e JOIN memory_item_versions v ON v.tenant_id=e.tenant_id AND v.id=e.item_id WHERE v.binding_id=$1 AND v.sensitivity=ANY($2)").bind(scope.binding_id).bind(&scope.sensitivities).fetch_one(&mut *a.tx).await?;
        let snapshot = a.snapshot;
        a.commit().await?;
        Ok(
            json!({"vectors":vectors,"snapshot_revision":snapshot,"cache":"ephemeral_ids_only_regenerate"}),
        )
    }
    /// The family orchestrator binds this cursor and snapshot to its export job.
    /// Composite ordering preserves every model space for the same source ID.
    pub async fn export_derived(
        &self,
        scope: &Scope,
        fence: &Fence,
        snapshot: i64,
        after: Option<&str>,
    ) -> Result<Value> {
        let mut a = self
            .store
            .access(scope, fence, "memory.export", false)
            .await?;
        if a.snapshot != snapshot {
            return Err(Error::Expired);
        }
        let cursor: Option<(String, Value)> = after.map(serde_json::from_str).transpose()?;
        let mut rows:Vec<(String,i64,Value,Vec<f64>)>=sqlx::query_as("SELECT e.item_id,e.item_revision,e.model_space,e.embedding FROM memory_retrieval_vectors e JOIN memory_item_versions v ON v.tenant_id=e.tenant_id AND v.id=e.item_id WHERE v.binding_id=$1 AND v.sensitivity=ANY($2) AND ($3::text IS NULL OR (e.item_id,e.model_space)>($3,$4::jsonb)) AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=v.tenant_id AND f.lineage_id=v.lineage_id) ORDER BY e.item_id,e.model_space LIMIT 201")
            .bind(scope.binding_id).bind(&scope.sensitivities).bind(cursor.as_ref().map(|c|&c.0)).bind(cursor.as_ref().map(|c|&c.1)).fetch_all(&mut *a.tx).await?;
        let more = rows.len() > 200;
        rows.truncate(200);
        let next = if more {
            rows.last()
                .map(|r| serde_json::to_string(&(&r.0, &r.2)))
                .transpose()?
        } else {
            None
        };
        a.commit().await?;
        Ok(json!({"vectors":rows,"next_cursor":next,"snapshot_revision":snapshot}))
    }
    pub async fn invalidate(&self, scope: &Scope, fence: &Fence) -> Result<()> {
        let mut a = self
            .store
            .access(scope, fence, "memory.erase", true)
            .await?;
        sqlx::query("DELETE FROM memory_retrieval_cache WHERE binding_id=$1")
            .bind(scope.binding_id)
            .execute(&mut *a.tx)
            .await?;
        sqlx::query("DELETE FROM memory_retrieval_vectors e USING memory_item_versions v WHERE e.tenant_id=v.tenant_id AND e.item_id=v.id AND v.binding_id=$1 AND EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=v.tenant_id AND f.lineage_id=v.lineage_id)")
            .bind(scope.binding_id).execute(&mut *a.tx).await?;
        a.commit().await
    }
    pub async fn verify_derived_absent(&self, scope: &Scope, fence: &Fence) -> Result<bool> {
        let mut a = self
            .store
            .access(scope, fence, "memory.erase", false)
            .await?;
        let remaining:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_retrieval_vectors e JOIN memory_item_versions v ON v.tenant_id=e.tenant_id AND v.id=e.item_id JOIN memory_item_erasure_fences f ON f.tenant_id=v.tenant_id AND f.lineage_id=v.lineage_id WHERE v.binding_id=$1) OR EXISTS(SELECT 1 FROM memory_search_documents d JOIN memory_item_versions v ON v.tenant_id=d.tenant_id AND v.id=d.item_id JOIN memory_item_erasure_fences f ON f.tenant_id=v.tenant_id AND f.lineage_id=v.lineage_id WHERE v.binding_id=$1) OR EXISTS(SELECT 1 FROM memory_retrieval_cache WHERE binding_id=$1)").bind(scope.binding_id).fetch_one(&mut *a.tx).await?;
        a.commit().await?;
        Ok(!remaining)
    }
}

impl Retrieval {
    /// Content-free evidence export; selections are withheld as a unit if any
    /// referenced object is no longer permitted. Erased rows retain no IDs.
    pub async fn export_receipts(
        &self,
        scope: &Scope,
        fence: &Fence,
        after: Option<memory_protocol::Uuid>,
    ) -> Result<Value> {
        let mut a = self
            .store
            .access(scope, fence, "memory.export", false)
            .await?;
        let mut rows:Vec<(memory_protocol::Uuid,Value)>=sqlx::query_as("SELECT r.id,jsonb_build_object('id',r.id,'actor_id',r.actor_id,'purpose',r.purpose,'source_revision',r.source_revision,'invalidated',r.invalidated,'created_at',r.created_at,'selection',CASE WHEN NOT EXISTS(SELECT 1 FROM jsonb_array_elements(r.selection) s WHERE NOT EXISTS(SELECT 1 FROM memory_item_versions v WHERE v.binding_id=r.binding_id AND v.id=s->>'id' AND v.sensitivity=ANY($3) AND v.payload IS NOT NULL) AND NOT EXISTS(SELECT 1 FROM memory_write_candidates c WHERE c.binding_id=r.binding_id AND c.id=s->>'id' AND c.sensitivity=ANY($3) AND c.payload IS NOT NULL)) THEN r.selection ELSE NULL END) FROM memory_retrieval_receipts r WHERE r.binding_id=$1 AND ($2::uuid IS NULL OR r.id>$2) ORDER BY r.id LIMIT 201")
            .bind(scope.binding_id).bind(after).bind(&scope.sensitivities).fetch_all(&mut *a.tx).await?;
        let more = rows.len() > 200;
        rows.truncate(200);
        let next = if more { rows.last().map(|r| r.0) } else { None };
        a.commit().await?;
        Ok(json!({"items":rows.into_iter().map(|r|r.1).collect::<Vec<_>>(),"next_cursor":next}))
    }
}
