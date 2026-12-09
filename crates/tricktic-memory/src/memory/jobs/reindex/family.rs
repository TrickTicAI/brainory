//! Source-qualified copies for data/recovery composition (EX-CORE-12/28).
use super::*;
use crate::memory::store::items::family::FamilyRegistration;
pub const REGISTRATION: FamilyRegistration = FamilyRegistration {
    family: "D10.embeddings",
    schema_version: 1,
    owner: "EX-CORE-25",
    hooks: &[
        "export_page",
        "erase_batch",
        "verify_absent",
        "restore_barrier",
        "expire_caches",
    ],
    copies: &[
        "memory_embedding_work.source",
        "memory_embedding_pending.item_id",
        "memory_embedding_pending.identity_mac",
        "memory_embedding_work.item_id",
        "memory_embedding_reindexes.selection",
        "memory_embedding_reindexes.reference",
        "memory_embedding_vector_lineage",
        "memory_embedding_shadows.query",
        "memory_embedding_shadows.old_vector",
        "memory_embedding_shadows.result",
        "memory_embedding_previews.request",
        "memory_embedding_previews.context",
        "memory_embedding_previews.digest",
        "memory_embedding_mutations.response",
        "memory_embedding_mutations.request_mac",
    ],
    evidence: "memory::jobs::reindex::tests",
};
pub const COLLECTIONS: &[&str] = &["spaces", "reads", "reindexes", "work", "shadows", "lineage"];
impl Reindex {
    /// Export all collections plus the D1 vector and D9/D10 accounting hooks.
    /// A changed snapshot requires restarting; transient queries are not portable.
    pub async fn export_page(
        &self,
        scope: &Scope,
        fence: &Fence,
        snapshot: i64,
        collection: &str,
        after: Option<&str>,
    ) -> Result<Value> {
        let mut a = self
            .store
            .access(scope, fence, "memory.export", false)
            .await?;
        if a.snapshot != snapshot {
            return Err(Error::Conflict);
        }
        let source=match collection {
            "spaces"=>"SELECT id::text cursor,to_jsonb(e) payload FROM memory_embedding_spaces e WHERE binding_id=$1",
            "reads"=>"SELECT binding_id::text cursor,to_jsonb(e) payload FROM memory_embedding_reads e WHERE binding_id=$1",
            "reindexes"=>"SELECT id::text cursor,to_jsonb(e) payload FROM memory_embedding_reindexes e WHERE binding_id=$1 AND actor_id=$2",
            "work"=>"SELECT w.reindex_id::text||':'||lpad(w.ordinal::text,10,'0') cursor,to_jsonb(w) payload FROM memory_embedding_work w JOIN memory_embedding_reindexes r ON r.id=w.reindex_id WHERE r.binding_id=$1 AND r.actor_id=$2",
            "shadows"=>"SELECT id::text cursor,to_jsonb(e)-'query'-'old_vector' payload FROM memory_embedding_shadows e WHERE binding_id=$1 AND actor_id=$2",
            "lineage"=>"SELECT l.space_id::text||':'||l.item_id cursor,to_jsonb(l) payload FROM memory_embedding_vector_lineage l WHERE l.binding_id=$1",
            _=>return Err(Error::Invalid),
        };
        // Use a common actor parameter for configuration and content collections.
        let query=format!("SELECT cursor,payload FROM ({source}) s WHERE $2::uuid IS NOT NULL AND ($3::text IS NULL OR cursor>$3) ORDER BY cursor LIMIT 101");
        let mut rows: Vec<(String, Value)> = sqlx::query_as(&query)
            .bind(scope.binding_id)
            .bind(scope.actor_id)
            .bind(after)
            .fetch_all(&mut *a.tx)
            .await?;
        let more = rows.len() > 100;
        rows.truncate(100);
        let next = if more {
            rows.last().map(|r| r.0.clone())
        } else {
            None
        };
        for (_, payload) in &mut rows {
            let mut ids = Vec::new();
            if let Some(id) = payload["item_id"].as_str() {
                ids.push(id.to_owned());
            }
            if let Some(sources) = payload["reference"]["sources"].as_array() {
                for s in sources {
                    if let Some(id) = s["id"].as_str() {
                        ids.push(id.to_owned());
                    }
                }
            }
            if let Some(selected) = payload["selection"]["item_ids"].as_array() {
                for id in selected {
                    if let Some(id) = id.as_str() {
                        ids.push(id.to_owned());
                    }
                }
            }
            let mut permitted = true;
            for id in ids {
                match a.stored(&id).await {
                    Ok(row) => {
                        let r: Record = serde_json::from_value(row.payload)?;
                        if a.authorize_record(&r).is_err() {
                            permitted = false;
                        }
                    }
                    Err(_) => permitted = false,
                }
            }
            if !permitted {
                for key in [
                    "item_id",
                    "source",
                    "reference",
                    "selection",
                    "result",
                    "applicability",
                ] {
                    payload.as_object_mut().ok_or(Error::Invalid)?.remove(key);
                }
            }
        }
        a.commit().await?;
        Ok(
            json!({"family":REGISTRATION.family,"collection":collection,"items":rows.into_iter().map(|r|r.1).collect::<Vec<_>>(),"next_cursor":next,"snapshot_revision":snapshot,
            "vectors":"Export every native space through D1.retrieval_derived, including its matching lineage collection before restore.",
            "external_disposition":"External provider retention/deletion is unknown without a separately verified receipt."}),
        )
    }
    pub async fn erase_batch(&self, scope: &Scope, fence: &Fence, ledger: Uuid) -> Result<bool> {
        erase_batch(&self.store, scope, fence, ledger).await
    }
    pub async fn verify_absent(&self, scope: &Scope, fence: &Fence, ledger: Uuid) -> Result<bool> {
        verify_absent(&self.store, scope, fence, ledger).await
    }
    /// Call after the independent erasure ledger is applied, while restore_ready
    /// is false. Reindex metadata alone can never make an old index readable.
    pub async fn restore_barrier(&self, scope: &Scope, fence: &Fence) -> Result<()> {
        restore_barrier(&self.store, scope, fence).await
    }
    pub async fn expire_caches(&self) -> Result<u64> {
        if !self.enabled {
            return Err(Error::Unavailable);
        }
        let mut tx = self.pool.begin().await?;
        let previews=sqlx::query("UPDATE memory_embedding_previews SET request=NULL,context=NULL,digest=NULL WHERE expires_at<=clock_timestamp() AND request IS NOT NULL").execute(&mut *tx).await?.rows_affected();
        let shadows=sqlx::query("UPDATE memory_embedding_shadows SET query=NULL,old_vector=NULL,reference=NULL,result=NULL,revision=revision+1 WHERE created_at<clock_timestamp()-interval '15 minutes' AND (query IS NOT NULL OR result IS NOT NULL OR reference IS NOT NULL)").execute(&mut *tx).await?.rows_affected();
        tx.commit().await?;
        Ok(previews + shadows)
    }
}
async fn require(a: &mut Access, ledger: Uuid) -> Result<()> {
    let found: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE binding_id=$1 AND job_id=$2)",
    )
    .bind(a.scope.binding_id)
    .bind(ledger)
    .fetch_one(&mut *a.tx)
    .await?;
    if found {
        Ok(())
    } else {
        Err(Error::NotFound)
    }
}
async fn purge(a: &mut Access) -> Result<()> {
    // Derived scheduler cache is rebuilt boundedly from current admitted items.
    sqlx::query("DELETE FROM memory_embedding_pending WHERE binding_id=$1")
        .bind(a.scope.binding_id)
        .execute(&mut *a.tx)
        .await?;
    sqlx::query("DELETE FROM memory_retrieval_vectors e USING memory_embedding_vector_lineage l WHERE e.tenant_id=l.tenant_id AND e.item_id=l.item_id AND e.model_space=l.model_space AND l.binding_id=$1 AND (NOT EXISTS(SELECT 1 FROM memory_item_versions v WHERE v.tenant_id=l.tenant_id AND v.id=l.item_id AND v.is_latest AND v.status='active' AND v.payload IS NOT NULL AND v.revision=l.item_revision AND v.payload->'applicability'=l.applicability) OR l.incarnations IS DISTINCT FROM (SELECT array_agg(src.incarnation_id ORDER BY src.incarnation_id) FROM memory_item_sources src WHERE src.tenant_id=l.tenant_id AND src.item_id=l.item_id) OR EXISTS(SELECT 1 FROM memory_item_sources src WHERE src.tenant_id=l.tenant_id AND src.item_id=l.item_id AND (src.payload IS NULL OR src.payload->>'deleted_at' IS NOT NULL OR coalesce(src.payload->>'revoked','false')='true' OR coalesce(src.payload->'metadata'->>'revoked','false')='true')))")
        .bind(a.scope.binding_id).execute(&mut *a.tx).await?;
    sqlx::query("DELETE FROM memory_retrieval_vectors v USING memory_embedding_vector_lineage l,memory_item_store_state s WHERE v.tenant_id=l.tenant_id AND v.item_id=l.item_id AND v.model_space=l.model_space AND l.binding_id=s.binding_id AND l.binding_id=$1 AND ((l.policy_epochs,l.permission_revision,l.deletion_watermark)<>(s.policy_epochs,s.permission_revision,s.deletion_watermark) OR EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.binding_id=l.binding_id AND (f.lineage_id=l.lineage OR f.source_incarnation=ANY(l.incarnations))))")
        .bind(a.scope.binding_id).execute(&mut *a.tx).await?;
    sqlx::query("DELETE FROM memory_embedding_vector_lineage l WHERE l.binding_id=$1 AND NOT EXISTS(SELECT 1 FROM memory_retrieval_vectors v WHERE v.tenant_id=l.tenant_id AND v.item_id=l.item_id AND v.model_space=l.model_space)")
        .bind(a.scope.binding_id).execute(&mut *a.tx).await?;
    sqlx::query("UPDATE memory_embedding_work w SET source=NULL,item_id=NULL,state='skipped' FROM memory_embedding_reindexes r WHERE r.id=w.reindex_id AND r.binding_id=$1 AND EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.binding_id=r.binding_id AND (f.lineage_id=w.lineage OR f.source_incarnation=ANY(w.incarnations)))")
        .bind(a.scope.binding_id).execute(&mut *a.tx).await?;
    sqlx::query("UPDATE memory_embedding_reindexes SET selection=NULL,reference=NULL,state='needs_refresh',reason='source_erased',revision=revision+1 WHERE binding_id=$1 AND EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE binding_id=$1)")
        .bind(a.scope.binding_id).execute(&mut *a.tx).await?;
    // Queries/results can refer to several sources. Invalidate them as a unit.
    sqlx::query("UPDATE memory_embedding_shadows SET query=NULL,old_vector=NULL,result=NULL,reference=NULL,revision=revision+1 WHERE binding_id=$1 AND (query IS NOT NULL OR result IS NOT NULL OR reference IS NOT NULL)")
        .bind(a.scope.binding_id).execute(&mut *a.tx).await?;
    sqlx::query("UPDATE memory_embedding_previews SET request=NULL,context=NULL,digest=NULL,response=jsonb_build_object('invalidated',true) WHERE binding_id=$1")
        .bind(a.scope.binding_id).execute(&mut *a.tx).await?;
    sqlx::query(
        "UPDATE memory_embedding_mutations SET response=NULL,request_mac=NULL WHERE binding_id=$1",
    )
    .bind(a.scope.binding_id)
    .execute(&mut *a.tx)
    .await?;
    Ok(())
}
async fn absent(a: &mut Access, ledger: Uuid) -> Result<bool> {
    let dirty:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_embedding_vector_lineage l JOIN memory_item_erasure_fences f ON f.binding_id=l.binding_id AND (f.lineage_id=l.lineage OR f.source_incarnation=ANY(l.incarnations)) WHERE f.binding_id=$1 AND f.job_id=$2) OR EXISTS(SELECT 1 FROM memory_embedding_work w JOIN memory_embedding_reindexes r ON r.id=w.reindex_id JOIN memory_item_erasure_fences f ON f.binding_id=r.binding_id AND (f.lineage_id=w.lineage OR f.source_incarnation=ANY(w.incarnations)) WHERE f.binding_id=$1 AND f.job_id=$2 AND (w.source IS NOT NULL OR w.item_id IS NOT NULL)) OR EXISTS(SELECT 1 FROM memory_embedding_pending q JOIN memory_item_versions v ON v.binding_id=q.binding_id AND v.id=q.item_id JOIN memory_item_erasure_fences f ON f.tenant_id=v.tenant_id WHERE q.binding_id=$1 AND f.job_id=$2 AND (f.lineage_id=v.lineage_id OR EXISTS(SELECT 1 FROM memory_item_sources src WHERE src.tenant_id=v.tenant_id AND src.item_id=v.id AND src.incarnation_id=f.source_incarnation))) OR EXISTS(SELECT 1 FROM memory_embedding_shadows WHERE binding_id=$1 AND (query IS NOT NULL OR old_vector IS NOT NULL OR result IS NOT NULL))")
        .bind(a.scope.binding_id).bind(ledger).fetch_one(&mut *a.tx).await?;
    Ok(!dirty)
}

// Lifecycle-only composition never loads credential custody or invokes a provider.
pub async fn erase_batch(
    store: &ItemStore,
    scope: &Scope,
    fence: &Fence,
    ledger: Uuid,
) -> Result<bool> {
    let mut a = store.access(scope, fence, "memory.erase", true).await?;
    require(&mut a, ledger).await?;
    // Trigger scrubbing is synchronous with each durable fence. This hook
    // also reapplies it to a restored database before any read is enabled.
    purge(&mut a).await?;
    let result = absent(&mut a, ledger).await?;
    a.commit().await?;
    Ok(result)
}

pub async fn verify_absent(
    store: &ItemStore,
    scope: &Scope,
    fence: &Fence,
    ledger: Uuid,
) -> Result<bool> {
    let mut a = store.access(scope, fence, "memory.erase", false).await?;
    require(&mut a, ledger).await?;
    let result = absent(&mut a, ledger).await?;
    a.commit().await?;
    Ok(result)
}

pub async fn restore_barrier(store: &ItemStore, scope: &Scope, fence: &Fence) -> Result<()> {
    let mut a = store.access(scope, fence, "memory.erase", true).await?;
    purge(&mut a).await?;
    a.commit().await?;
    Ok(())
}
