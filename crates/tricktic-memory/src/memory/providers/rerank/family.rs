//! D10 closure: transient candidate scores, exports, evaluation copies and weights.
use super::*;
pub const FAMILY: &str = "D10.rerank";
pub const COPIES: &[&str] = &[
    "memory_provider_usage.response",
    "memory_retrieval_cache.selection",
    "memory_rerank_exports.rows",
    "memory_rerank_exports.manifest",
    "memory_rerank_exports.context",
    "memory_rerank_artifacts.files",
    "memory_rerank_evaluations.evidence",
    "memory_rerank_mutations.response",
];
impl Rerank {
    pub async fn erase_batch(&self, scope: &Scope, fence: &Fence, ledger: Uuid) -> Result<bool> {
        erase_batch(&self.store, scope, fence, ledger).await
    }
    pub async fn verify_absent(&self, scope: &Scope, fence: &Fence, ledger: Uuid) -> Result<bool> {
        verify_absent(&self.store, scope, fence, ledger).await
    }
    /// Collection records retain lineage, disposition and history, with bounded
    /// pagination. Scope is re-resolved and content sources rechecked per page.
    /// External weights are described by manifests, never implicitly fetched.
    pub async fn export_page(
        &self,
        scope: &Scope,
        fence: &Fence,
        after: Option<Uuid>,
    ) -> Result<Value> {
        let mut a = self
            .store
            .access(scope, fence, "memory.export", false)
            .await?;
        let rows:Vec<(Uuid,Value,Option<Value>)>=sqlx::query_as(
            "SELECT id,record,context FROM (
            SELECT e.id,jsonb_build_object('collection','training_exports','data',to_jsonb(e)) AS record,e.context FROM memory_rerank_exports e WHERE e.binding_id=$1
            UNION ALL SELECT a.id,jsonb_build_object('collection','artifacts','data',to_jsonb(a)),e.context FROM memory_rerank_artifacts a JOIN memory_rerank_exports e ON e.id=a.export_id WHERE a.binding_id=$1
            UNION ALL SELECT v.id,jsonb_build_object('collection','evaluations','data',to_jsonb(v)),e.context FROM memory_rerank_evaluations v JOIN memory_rerank_artifacts a ON a.id=v.artifact_id JOIN memory_rerank_exports e ON e.id=a.export_id WHERE v.binding_id=$1
            UNION ALL SELECT c.id,jsonb_build_object('collection','calibrations','data',to_jsonb(c)),NULL::jsonb FROM memory_rerank_calibrations c WHERE c.binding_id=$1
            UNION ALL SELECT s.binding_id,jsonb_build_object('collection','serving','data',to_jsonb(s)),e.context FROM memory_rerank_serving s LEFT JOIN memory_rerank_artifacts a ON a.id=s.artifact_id LEFT JOIN memory_rerank_exports e ON e.id=a.export_id WHERE s.binding_id=$1
            ) records WHERE ($2::uuid IS NULL OR id>$2) ORDER BY id LIMIT 101")
            .bind(scope.binding_id).bind(after).fetch_all(&mut *a.tx).await?;
        let mut records = Vec::new();
        let mut size = 0;
        let mut next = None;
        for (id, record, context) in rows {
            let bytes = serde_json::to_vec(&record)?.len();
            if bytes > 4 * 1024 * 1024 {
                return Err(Error::Unavailable);
            }
            if records.len() == 100 || size + bytes > 4 * 1024 * 1024 {
                break;
            }
            if let Some(context) = context {
                source::verify(
                    &mut a,
                    &serde_json::from_value::<Vec<SourceRef>>(context["sources"].clone())?,
                    &serde_json::from_value(context["selection"].clone())?,
                )
                .await?;
            }
            size += bytes;
            records.push(record);
            next = Some(id);
        }
        // A last nonempty page may return one empty follow-up page; this keeps
        // progress deterministic even when the byte bound splits a SQL page.
        a.commit().await?;
        Ok(
            json!({"family":FAMILY,"schema":"ade.rerank.family.v1","records":records,"next_cursor":next,
            "external_disposition":"Offline bundles and serving replicas require separate cleanup receipts. Owned tainted artifacts are unusable immediately; this is not model unlearning."}),
        )
    }
}
async fn absent(a: &mut Access, ledger: Uuid) -> Result<bool> {
    let dirty:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_rerank_exports e JOIN memory_item_erasure_fences f ON f.binding_id=e.binding_id AND (f.lineage_id=ANY(e.lineages) OR f.source_incarnation=ANY(e.incarnations)) WHERE e.binding_id=$1 AND f.job_id=$2 AND (e.rows IS NOT NULL OR e.context IS NOT NULL OR e.manifest IS NOT NULL)) OR EXISTS(SELECT 1 FROM memory_rerank_artifacts e JOIN memory_item_erasure_fences f ON f.binding_id=e.binding_id AND (f.lineage_id=ANY(e.lineages) OR f.source_incarnation=ANY(e.incarnations)) WHERE e.binding_id=$1 AND f.job_id=$2 AND (e.state='ready' OR e.files IS NOT NULL)) OR EXISTS(SELECT 1 FROM memory_rerank_evaluations e JOIN memory_item_erasure_fences f ON f.binding_id=e.binding_id AND (f.lineage_id=ANY(e.lineages) OR f.source_incarnation=ANY(e.incarnations)) WHERE e.binding_id=$1 AND f.job_id=$2 AND e.evidence IS NOT NULL)")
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
    let refs:Vec<(Uuid,Option<Uuid>)>=sqlx::query_as("SELECT lineage_id,source_incarnation FROM memory_item_erasure_fences WHERE binding_id=$1 AND job_id=$2")
            .bind(scope.binding_id).bind(ledger).fetch_all(&mut *a.tx).await?;
    if refs.is_empty() {
        return Err(Error::NotFound);
    }
    for (lineage, incarnation) in refs {
        sqlx::query("SELECT memory_rerank_invalidate($1,$2,$3,'source_erased')")
            .bind(scope.binding_id)
            .bind(lineage)
            .bind(incarnation)
            .execute(&mut *a.tx)
            .await?;
    }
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
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE binding_id=$1 AND job_id=$2)",
    )
    .bind(scope.binding_id)
    .bind(ledger)
    .fetch_one(&mut *a.tx)
    .await?;
    if !exists {
        return Err(Error::NotFound);
    }
    let result = absent(&mut a, ledger).await?;
    a.commit().await?;
    Ok(result)
}
