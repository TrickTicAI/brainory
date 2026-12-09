//! Bounded fixture-only transfer, never a live Metrix exporter or authority move.
//! Portable user archives/secret redaction/family closure belong to EX-CORE-28.
use super::*;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixturePage {
    pub schema: String,
    pub source_revision: String,
    pub snapshot_revision: i64,
    pub deletion_watermark: i64,
    pub items: Vec<Version>,
    pub erased: Vec<super::tombstone::Tombstone>,
    pub next_after: Option<String>,
}
#[derive(Debug, Serialize)]
pub struct Inventory {
    pub versions: i64,
    pub sources: i64,
    pub erased_versions: i64,
    pub snapshot_revision: i64,
    pub deletion_watermark: i64,
}
impl ItemStore {
    pub async fn enumerate(&self, scope: &Scope, fence: &Fence) -> Result<Inventory> {
        let mut a = self.access(scope, fence, "memory.export", false).await?;
        let (versions,erased):(i64,i64)=sqlx::query_as("SELECT count(*),count(*) FILTER(WHERE payload IS NULL) FROM memory_item_versions WHERE binding_id=$1 AND sensitivity=ANY($2)")
            .bind(scope.binding_id).bind(&scope.sensitivities).fetch_one(&mut *a.tx).await?;
        let sources:i64=sqlx::query_scalar("SELECT count(*) FROM memory_item_sources s JOIN memory_item_versions v ON v.tenant_id=s.tenant_id AND v.id=s.item_id WHERE v.binding_id=$1 AND v.sensitivity=ANY($2)")
            .bind(scope.binding_id).bind(&scope.sensitivities).fetch_one(&mut *a.tx).await?;
        let result = Inventory {
            versions,
            sources,
            erased_versions: erased,
            snapshot_revision: a.snapshot,
            deletion_watermark: fence.deletion_watermark,
        };
        a.commit().await?;
        Ok(result)
    }
    /// Caller binds this cursor to its authorized export job. A snapshot drift
    /// fails rather than silently skipping/repeating mutable offset pages.
    pub async fn export_page(
        &self,
        scope: &Scope,
        fence: &Fence,
        snapshot: i64,
        after: Option<&str>,
        limit: i64,
    ) -> Result<FixturePage> {
        if !(1..=200).contains(&limit) {
            return Err(Error::Invalid);
        }
        let mut a = self.access(scope, fence, "memory.export", false).await?;
        if snapshot != a.snapshot {
            return Err(Error::Expired);
        }
        let rows: Vec<Stored> = sqlx::query_as("SELECT v.id,v.lineage_id,v.revision,v.recorded_until,v.successor_id,CASE WHEN EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=v.tenant_id AND f.lineage_id=v.lineage_id) THEN 'null'::jsonb ELSE coalesce(v.payload,'null'::jsonb) END AS payload FROM memory_item_versions v WHERE v.tenant_id=$1 AND v.binding_id=$2 AND v.sensitivity=ANY($3) AND ($4::text IS NULL OR v.id>$4) ORDER BY v.id LIMIT $5")
        .bind(scope.tenant_id)
        .bind(scope.binding_id)
        .bind(&scope.sensitivities)
        .bind(after)
        .bind(limit + 1)
        .fetch_all(&mut *a.tx)
        .await?;
        let more = rows.len() > limit as usize;
        let mut items = Vec::new();
        let mut erased = Vec::new();
        let mut last = None;
        for row in rows.into_iter().take(limit as usize) {
            last = Some(row.id.clone());
            if row.payload.is_null() {
                erased.push(a.tombstone(&row.id).await?)
            } else {
                items.push(a.hydrate(row).await?)
            }
        }
        let next_after = if more { last } else { None };
        a.commit().await?;
        Ok(FixturePage {
            schema: FIXTURE_SCHEMA.into(),
            source_revision: SOURCE_REVISION.into(),
            snapshot_revision: snapshot,
            deletion_watermark: fence.deletion_watermark,
            items,
            erased,
            next_after,
        })
    }
    /// Atomic fixture import. Existing identities, malformed links, key collisions
    /// or any fenced lineage/source reject the whole transaction. No upsert can
    /// replace history. Larger datasets stage through EX-CORE-31's owned transform.
    pub async fn import_fixture(
        &self,
        scope: &Scope,
        fence: &Fence,
        page: FixturePage,
    ) -> Result<()> {
        if page.schema != FIXTURE_SCHEMA
            || page.source_revision != SOURCE_REVISION
            || page.items.len() + page.erased.len() > 200
            || page.next_after.is_some()
            || page.deletion_watermark != fence.deletion_watermark
        {
            return Err(Error::Invalid);
        }
        let mut a = self
            .access(scope, fence, "memory.manage_content", true)
            .await?;
        for v in &page.items {
            // Preserve legacy scope/provenance exactly; never infer a branch or
            // silently convert unknown provenance into approved project memory.
            if v.record.provenance_completeness != Completeness::Verified
                && v.record.review_status != "approved"
                && v.record.applicability != Applicability::Quarantine
            {
                return Err(Error::Invalid);
            }
            a.insert_history(v).await?;
        }
        for marker in &page.erased {
            a.import_tombstone(marker).await?;
        }
        // Structural reciprocity and half-open transaction boundaries survive
        // import, including all non-current versions, not only the latest row.
        let broken:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_versions v LEFT JOIN memory_item_versions p ON p.tenant_id=v.tenant_id AND p.id=v.predecessor_id WHERE v.binding_id=$1 AND v.predecessor_id IS NOT NULL AND (p.id IS NULL OR p.binding_id<>v.binding_id OR p.lineage_id<>v.lineage_id OR p.revision+1<>v.revision OR p.successor_id IS DISTINCT FROM v.id OR p.recorded_until IS DISTINCT FROM v.recorded_from))")
            .bind(scope.binding_id).fetch_one(&mut *a.tx).await?;
        if broken {
            return Err(Error::Invalid);
        }
        a.advance().await?;
        a.commit().await?;
        Ok(())
    }
    pub async fn resolve_alias(
        &self,
        scope: &Scope,
        fence: &Fence,
        alias: &ExternalAlias,
    ) -> Result<Version> {
        let mut a = self.access(scope, fence, "memory.inspect", false).await?;
        let needle = serde_json::json!([{"origin_system":alias.origin_system,"object_type":alias.object_type,"object_id":alias.object_id}]);
        let rows: Vec<Stored> = sqlx::query_as(&format!(
            "{VISIBLE} AND v.is_latest AND v.payload->'aliases' @> $4 LIMIT 2"
        ))
        .bind(scope.tenant_id)
        .bind(scope.binding_id)
        .bind(&scope.sensitivities)
        .bind(needle)
        .fetch_all(&mut *a.tx)
        .await?;
        if rows.len() != 1 {
            return Err(Error::NotFound);
        }
        let result = a
            .hydrate(rows.into_iter().next().ok_or(Error::NotFound)?)
            .await?;
        a.commit().await?;
        Ok(result)
    }
}
