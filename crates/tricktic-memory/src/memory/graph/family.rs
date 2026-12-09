//! D4 family adapter for EX-CORE-28's closed registry.
use super::*;
use crate::memory::jobs::family::{Family, Registry};
pub const FAMILY: &str = "D4.graph";
pub const REGISTRATION: crate::memory::store::items::family::FamilyRegistration =
    crate::memory::store::items::family::FamilyRegistration {
        family: FAMILY,
        schema_version: 1,
        owner: "EX-CORE-18",
        hooks: &[
            "export_history",
            "export_enrichment",
            "export_links",
            "export_migration_history",
            "export_page",
            "erase_batch",
            "verify_absent",
        ],
        copies: &[
            "memory_graph_entities",
            "memory_graph_evidence",
            "memory_graph_memberships.names",
            "memory_graph_relations.provenance",
            "memory_graph_relation_history.payload",
            "memory_graph_previews",
            "memory_graph_enrichment",
            "memory_metrix_graph_history.payload",
            "memory_metrix_graph_history.sha256",
            "memory_metrix_graph_history.projection_sha256",
            "memory_metrix_graph_imports.manifest",
        ],
        evidence: "memory::graph::tests",
    };
impl Graph {
    /// Private owner export of source history, including evidence-less rows.
    /// This does not turn imported metadata into serving graph evidence.
    pub async fn export_migration_history(
        &self,
        s: &Scope,
        f: &Fence,
        snapshot: i64,
        after: Option<Uuid>,
    ) -> jobs::Result<Value> {
        let mut a = self.store.access(s, f, "memory.export", false).await?;
        if a.snapshot != snapshot {
            return Err(jobs::Error::Conflict);
        }
        sqlx::query("SET LOCAL statement_timeout='2000ms'")
            .execute(&mut *a.tx)
            .await?;
        // One original row is bounded by the importer. Fetch only the next ID
        // for pagination rather than another potentially large private payload.
        let ids:Vec<Uuid>=sqlx::query_scalar("SELECT h.native_id FROM memory_metrix_graph_history h WHERE h.binding_id=$1 AND h.tenant_id=$2 AND h.payload IS NOT NULL AND h.sensitivities<@$3::text[] AND ($4::uuid IS NULL OR h.native_id>$4) AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=h.tenant_id AND (f.lineage_id=ANY(h.lineages) OR f.source_incarnation=ANY(h.incarnations))) ORDER BY h.native_id LIMIT 2")
            .bind(s.binding_id).bind(s.tenant_id).bind(&s.sensitivities).bind(after).fetch_all(&mut *a.tx).await?;
        let mut items = vec![];
        if let Some(id) = ids.first() {
            let payload:Value=sqlx::query_scalar("SELECT payload FROM memory_metrix_graph_history WHERE binding_id=$1 AND native_id=$2")
                .bind(s.binding_id).bind(id).fetch_one(&mut *a.tx).await?;
            items.push(payload);
        }
        let next = if ids.len() > 1 {
            ids.first().copied()
        } else {
            None
        };
        a.commit().await?;
        Ok(
            json!({"schema":"tricktic.memory.metrix_graph_history.v1","items":items,"next_cursor":next,"snapshot_revision":snapshot,"serving_evidence":false}),
        )
    }
    pub async fn export_enrichment(
        &self,
        s: &Scope,
        f: &Fence,
        after: Option<Uuid>,
    ) -> jobs::Result<Value> {
        let mut a = self.store.access(s, f, "memory.export", false).await?;
        sqlx::query("SET LOCAL statement_timeout='2000ms'")
            .execute(&mut *a.tx)
            .await?;
        let rows=sqlx::query("SELECT job_id,to_jsonb(e) AS payload FROM memory_graph_enrichment e WHERE binding_id=$1 AND actor_id=$2 AND sensitivities<@$3::text[] AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=e.tenant_id AND (f.lineage_id=ANY(e.lineages) OR f.source_incarnation=ANY(e.incarnations))) AND ($4::uuid IS NULL OR job_id>$4) ORDER BY job_id LIMIT 101").bind(s.binding_id).bind(s.actor_id).bind(&s.sensitivities).bind(after).fetch_all(&mut *a.tx).await?;
        let more = rows.len() > 100;
        let mut last = None;
        let mut items = vec![];
        for row in rows.into_iter().take(100) {
            last = Some(row.try_get::<Uuid, _>("job_id")?);
            items.push(row.try_get::<Value, _>("payload")?);
        }
        a.commit().await?;
        Ok(json!({"items":items,"next_cursor":if more{last}else{None}}))
    }
    pub async fn export_history(
        &self,
        s: &Scope,
        f: &Fence,
        evidence: Uuid,
        snapshot: i64,
        after: Option<Uuid>,
    ) -> jobs::Result<Value> {
        let mut a = self.store.access(s, f, "memory.export", false).await?;
        sqlx::query("SET LOCAL statement_timeout='2000ms'")
            .execute(&mut *a.tx)
            .await?;
        if a.snapshot != snapshot {
            return Err(jobs::Error::Conflict);
        }
        let query="SELECT h.id,to_jsonb(h) AS payload FROM memory_graph_relation_history h JOIN memory_graph_evidence e ON e.id=h.evidence_id WHERE e.id=$1 AND e.binding_id=$2 AND e.sensitivity=ANY($3) AND e.migration_sensitivities<@$3::text[] AND ($4::uuid IS NULL OR h.id>$4) AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=e.tenant_id AND (f.lineage_id=ANY(e.lineages) OR f.source_incarnation=ANY(e.incarnations))) ORDER BY h.id LIMIT 101";
        let rows = sqlx::query(query)
            .bind(evidence)
            .bind(s.binding_id)
            .bind(&s.sensitivities)
            .bind(after)
            .fetch_all(&mut *a.tx)
            .await?;
        let more = rows.len() > 100;
        let mut last = None;
        let mut items = vec![];
        for row in rows.into_iter().take(100) {
            last = Some(row.try_get::<Uuid, _>("id")?);
            items.push(row.try_get::<Value, _>("payload")?);
        }
        a.commit().await?;
        Ok(json!({"items":items,"next_cursor":if more{last}else{None}}))
    }
    /// Subpages prevent a high-degree evidence record from creating an unbounded archive row.
    #[allow(clippy::too_many_arguments)]
    pub async fn export_links(
        &self,
        s: &Scope,
        f: &Fence,
        evidence: Uuid,
        snapshot: i64,
        edges: bool,
        after: Option<Uuid>,
    ) -> jobs::Result<Value> {
        let mut a = self.store.access(s, f, "memory.export", false).await?;
        sqlx::query("SET LOCAL statement_timeout='2000ms'")
            .execute(&mut *a.tx)
            .await?;
        if a.snapshot != snapshot {
            return Err(jobs::Error::Conflict);
        }
        let authorized:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_graph_evidence e WHERE e.id=$1 AND e.binding_id=$2 AND e.sensitivity=ANY($3) AND e.migration_sensitivities<@$3::text[] AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=e.tenant_id AND (f.lineage_id=ANY(e.lineages) OR f.source_incarnation=ANY(e.incarnations))))").bind(evidence).bind(s.binding_id).bind(&s.sensitivities).fetch_one(&mut *a.tx).await?;
        if !authorized {
            return Err(jobs::Error::NotFound);
        }
        let query = if edges {
            "SELECT id,to_jsonb(r) AS payload FROM memory_graph_relations r WHERE evidence_id=$1 AND ($2::uuid IS NULL OR id>$2) ORDER BY id LIMIT 101"
        } else {
            "SELECT m.entity_id AS id,to_jsonb(m)||jsonb_build_object('entity',jsonb_build_object('id',g.id,'kind',g.kind,'canonical_name',m.names->>0,'revision',g.revision,'merged_into',g.merged_into,'applicability_key',g.applicability_key)) AS payload FROM memory_graph_memberships m JOIN memory_graph_entities g ON g.id=m.entity_id WHERE m.evidence_id=$1 AND ($2::uuid IS NULL OR m.entity_id>$2) ORDER BY m.entity_id LIMIT 101"
        };
        let rows = sqlx::query(query)
            .bind(evidence)
            .bind(after)
            .fetch_all(&mut *a.tx)
            .await?;
        let more = rows.len() > 100;
        let mut last = None;
        let mut items = vec![];
        for row in rows.into_iter().take(100) {
            last = Some(row.try_get::<Uuid, _>("id")?);
            items.push(row.try_get::<Value, _>("payload")?);
        }
        a.commit().await?;
        Ok(
            json!({"items":items,"next_cursor":if more{last}else{None},"snapshot_revision":snapshot}),
        )
    }
    pub fn register_family(&self, r: &mut Registry) -> jobs::Result<()> {
        r.register(FAMILY, std::sync::Arc::new(self.clone()))
    }
    pub async fn items(&self, s: &Scope, f: &Fence, id: Uuid, q: Query) -> Result<Value> {
        q.validate()?;
        let mut a = self.store.access(s, f, "memory.inspect", false).await?;
        if f.mode == memory_protocol::memory::Mode::Off {
            return Err(Error::Denied);
        }
        self.visible_entity(&mut a, id, q.workspace_id, q.observation_id)
            .await?;
        let pos = Self::decode(&a, &q, &format!("items/{id}"))?;
        let limit = q.limit.unwrap_or(50).clamp(1, 100);
        let query=format!("{}, members AS (SELECT ve.record || jsonb_build_object('evidence_family',CASE WHEN ve.candidate_id IS NULL THEN 'items' ELSE 'candidates' END,'candidate_id',ve.candidate_id) AS record,m.evidence_id,row_number() OVER(PARTITION BY ve.current_item_id,ve.candidate_id ORDER BY m.evidence_id) AS rank FROM memory_graph_memberships m JOIN ve ON ve.id=m.evidence_id WHERE m.entity_id=$5) SELECT record,evidence_id FROM members WHERE rank=1 AND ($6::uuid IS NULL OR evidence_id>$6) ORDER BY evidence_id LIMIT $7",read::VISIBLE);
        let rows = sqlx::query(&query)
            .bind(s.binding_id)
            .bind(&s.sensitivities)
            .bind(q.workspace_id)
            .bind(q.observation_id)
            .bind(id)
            .bind(pos.after)
            .bind((limit + 1) as i64)
            .fetch_all(&mut *a.tx)
            .await?;
        let more = rows.len() > limit;
        let mut items = vec![];
        let mut last = None;
        for row in rows.into_iter().take(limit) {
            last = Some(row.try_get::<Uuid, _>("evidence_id")?);
            items.push(row.try_get::<Value, _>("record")?);
        }
        let cursor = if more {
            Some(Self::encode(
                &a,
                &q,
                &format!("items/{id}"),
                read::Position {
                    after: last,
                    ..Default::default()
                },
            )?)
        } else {
            None
        };
        a.commit().await?;
        Ok(json!({"items":items,"next_cursor":cursor}))
    }
}
#[async_trait::async_trait]
impl Family for Graph {
    async fn export_page(&self, s: &Scope, f: &Fence, after: Option<Uuid>) -> jobs::Result<Value> {
        let mut a = self.store.access(s, f, "memory.export", false).await?;
        sqlx::query("SET LOCAL statement_timeout='2000ms'")
            .execute(&mut *a.tx)
            .await?;
        // Each evidence entry has independently scoped memberships/edge copies.
        let query="SELECT e.id,to_jsonb(e) AS evidence FROM memory_graph_evidence e WHERE e.binding_id=$1 AND e.sensitivity=ANY($2) AND e.migration_sensitivities<@$2::text[] AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=e.tenant_id AND (f.lineage_id=ANY(e.lineages) OR f.source_incarnation=ANY(e.incarnations))) AND ($3::uuid IS NULL OR e.id>$3) ORDER BY e.id LIMIT 51";
        let rows = sqlx::query(query)
            .bind(s.binding_id)
            .bind(&s.sensitivities)
            .bind(after)
            .fetch_all(&mut *a.tx)
            .await?;
        let more = rows.len() > 50;
        let mut items = vec![];
        let mut last = None;
        for row in rows.into_iter().take(50) {
            last = Some(row.try_get::<Uuid, _>("id")?);
            items.push(json!({"evidence":row.try_get::<Value,_>("evidence")?,"links":{"evidence_id":last,"members_cursor":null,"edges_cursor":null,"history_cursor":null}}));
        }
        let snapshot = a.snapshot;
        a.commit().await?;
        Ok(
            json!({"schema":SCHEMA,"family":FAMILY,"items":items,"next_cursor":if more{last}else{None},"snapshot_revision":snapshot}),
        )
    }
    async fn export_effects(
        &self,
        s: &Scope,
        f: &Fence,
        job: Uuid,
        after: i64,
    ) -> jobs::Result<Value> {
        let mut a = self.store.access(s, f, "memory.export", false).await?;
        sqlx::query("SET LOCAL statement_timeout='2000ms'")
            .execute(&mut *a.tx)
            .await?;
        let rows:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(e) FROM memory_job_effects e JOIN memory_jobs j ON j.id=e.job_id WHERE j.binding_id=$1 AND j.actor_id=$2 AND j.id=$3 AND e.checkpoint>$4 ORDER BY e.checkpoint LIMIT 10").bind(s.binding_id).bind(s.actor_id).bind(job).bind(after).fetch_all(&mut *a.tx).await?;
        a.commit().await?;
        Ok(json!({"effects":rows}))
    }
    async fn export_events(
        &self,
        s: &Scope,
        f: &Fence,
        after: Option<Uuid>,
    ) -> jobs::Result<Value> {
        self.export_page(s, f, after).await
    }
    async fn erase_batch(&self, s: &Scope, f: &Fence, ledger: Uuid) -> jobs::Result<bool> {
        let mut a = self.store.access(s, f, "memory.erase", true).await?;
        let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE binding_id=$1 AND job_id=$2)").bind(s.binding_id).bind(ledger).fetch_one(&mut *a.tx).await?;
        if !exists {
            return Err(jobs::Error::Denied);
        }
        sqlx::query("SET LOCAL statement_timeout='2000ms'")
            .execute(&mut *a.tx)
            .await?;
        let bindings: Vec<Uuid> = sqlx::query_scalar("WITH doomed AS (SELECT DISTINCT e.id FROM memory_graph_evidence e JOIN memory_item_erasure_fences f ON e.tenant_id=f.tenant_id AND (f.lineage_id=ANY(e.lineages) OR f.source_incarnation=ANY(e.incarnations)) WHERE f.binding_id=$1 AND f.job_id=$2 ORDER BY e.id LIMIT 100) DELETE FROM memory_graph_evidence e USING doomed d WHERE e.id=d.id RETURNING e.binding_id").bind(s.binding_id).bind(ledger).fetch_all(&mut *a.tx).await?;
        sqlx::query("WITH doomed AS (SELECT DISTINCT e.job_id FROM memory_graph_enrichment e JOIN memory_item_erasure_fences f ON e.tenant_id=f.tenant_id AND (f.lineage_id=ANY(e.lineages) OR f.source_incarnation=ANY(e.incarnations)) WHERE f.binding_id=$1 AND f.job_id=$2 ORDER BY e.job_id LIMIT 100) DELETE FROM memory_graph_enrichment e USING doomed d WHERE e.job_id=d.job_id").bind(s.binding_id).bind(ledger).execute(&mut *a.tx).await?;
        sqlx::query("UPDATE memory_metrix_graph_imports SET manifest='{\"invalidated\":true}'::jsonb,completed=false WHERE binding_id=$1")
            .bind(s.binding_id).execute(&mut *a.tx).await?;
        sqlx::query("WITH doomed AS (SELECT DISTINCT h.binding_id,h.native_id FROM memory_metrix_graph_history h JOIN memory_item_erasure_fences f ON h.tenant_id=f.tenant_id AND (f.lineage_id=ANY(h.lineages) OR f.source_incarnation=ANY(h.incarnations)) WHERE f.binding_id=$1 AND f.job_id=$2 AND h.payload IS NOT NULL ORDER BY h.binding_id,h.native_id LIMIT 100) UPDATE memory_metrix_graph_history h SET payload=NULL,sha256=NULL,projection_sha256=NULL FROM doomed d WHERE h.binding_id=d.binding_id AND h.native_id=d.native_id")
            .bind(s.binding_id).bind(ledger).execute(&mut *a.tx).await?;
        for binding in bindings
            .into_iter()
            .chain([s.binding_id])
            .collect::<BTreeSet<_>>()
        {
            sqlx::query("SELECT memory_graph_cleanup($1)")
                .bind(binding)
                .execute(&mut *a.tx)
                .await?;
        }
        a.commit().await?;
        self.verify_absent(s, f, ledger).await
    }
    async fn verify_absent(&self, s: &Scope, f: &Fence, ledger: Uuid) -> jobs::Result<bool> {
        let mut a = self.store.access(s, f, "memory.erase", false).await?;
        let (exists,remains):(bool,bool)=sqlx::query_as("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE binding_id=$1 AND job_id=$2),EXISTS(SELECT 1 FROM memory_graph_evidence e JOIN memory_item_erasure_fences f ON e.tenant_id=f.tenant_id AND (f.lineage_id=ANY(e.lineages) OR f.source_incarnation=ANY(e.incarnations)) WHERE f.binding_id=$1 AND f.job_id=$2) OR EXISTS(SELECT 1 FROM memory_graph_enrichment e JOIN memory_item_erasure_fences f ON e.tenant_id=f.tenant_id AND (f.lineage_id=ANY(e.lineages) OR f.source_incarnation=ANY(e.incarnations)) WHERE f.binding_id=$1 AND f.job_id=$2)").bind(s.binding_id).bind(ledger).fetch_one(&mut *a.tx).await?;
        let history_remains:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_metrix_graph_history h JOIN memory_item_erasure_fences f ON h.tenant_id=f.tenant_id AND (f.lineage_id=ANY(h.lineages) OR f.source_incarnation=ANY(h.incarnations)) WHERE f.binding_id=$1 AND f.job_id=$2 AND (h.payload IS NOT NULL OR h.sha256 IS NOT NULL OR h.projection_sha256 IS NOT NULL))")
            .bind(s.binding_id).bind(ledger).fetch_one(&mut *a.tx).await?;
        a.commit().await?;
        Ok(exists && !remains && !history_remains)
    }
}
