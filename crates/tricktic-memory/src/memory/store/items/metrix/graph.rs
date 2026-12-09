//! Original D4 history. Imported metadata alone cannot authorize serving edges.
use super::*;
use crate::memory::candidates::Candidate;
use serde_json::json;
use std::collections::BTreeSet;

mod serving;
pub use serving::ServingResult;

pub const VERSION: &str = "tricktic.memory.metrix_graph.v1";
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub relation: String,
    pub source_id: String,
    pub native_id: Uuid,
    pub sha256: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub contract_version: String,
    pub source_head: String,
    pub source_manifest_sha256: String,
    pub snapshot_id: Uuid,
    pub mapping: Mapping,
    pub rows: Vec<Receipt>,
    pub native_import_complete: bool,
    pub production_ready: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub family: String,
    pub source_id: String,
    pub revision: i64,
    pub lineage_id: Uuid,
    pub lineages: Vec<Uuid>,
    pub incarnations: Vec<Uuid>,
    pub sensitivity: String,
    pub applicability: Applicability,
    pub potentially_serving: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Row {
    pub relation: String,
    pub source_id: String,
    pub native_id: Uuid,
    pub sha256: String,
    pub original: Value,
    pub links: Value,
    pub evidence: Vec<Evidence>,
    pub dependencies: Vec<Evidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub names: Option<Vec<String>>,
}
fn domain(relation: &str) -> Result<&'static str> {
    match relation {
        "memory_entities" => Ok("graph_entity"),
        "memory_entity_aliases" => Ok("graph_alias"),
        "memory_graph_retrieval_failures" => Ok("graph_failure"),
        "memory_graph_edges" => Ok("graph_edge"),
        _ => Err(Error::Invalid),
    }
}
impl Manifest {
    fn validate(&self, s: &Scope, f: &Fence) -> Result<()> {
        if self.contract_version != VERSION
            || self.native_import_complete
            || self.rows.len() > 100_000
        {
            return Err(Error::Invalid);
        }
        super::Manifest {
            contract_version: super::VERSION.into(),
            source_head: self.source_head.clone(),
            source_manifest_sha256: self.source_manifest_sha256.clone(),
            snapshot_id: self.snapshot_id,
            mapping: self.mapping.clone(),
            groups: vec![],
            deletions: vec![],
            production_ready: self.production_ready,
        }
        .validate(s, f)?;
        let mut ids = BTreeSet::new();
        for r in &self.rows {
            if r.source_id.is_empty()
                || r.source_id.len() > 256
                || !hash(&r.sha256)
                || r.native_id
                    != stable_id(
                        domain(&r.relation)?,
                        &self.mapping.source_owner,
                        &r.source_id,
                    )
                || !ids.insert(r.native_id)
            {
                return Err(Error::Invalid);
            }
        }
        Ok(())
    }
}
async fn prerequisites(a: &mut Access, p: &Manifest) -> Result<()> {
    // Both earlier families must be pinned to exactly this archive and scope.
    for table in ["memory_metrix_imports", "memory_metrix_candidate_imports"] {
        let saved: Option<Value> = sqlx::query_scalar(&format!(
            "SELECT manifest FROM {table} WHERE binding_id=$1 AND completed"
        ))
        .bind(a.scope.binding_id)
        .fetch_optional(&mut *a.tx)
        .await?;
        let saved = saved.ok_or(Error::Incomplete)?;
        if saved["source_head"] != p.source_head
            || saved["source_manifest_sha256"] != p.source_manifest_sha256
            || saved["snapshot_id"] != json!(p.snapshot_id)
            || saved["mapping"] != serde_json::to_value(&p.mapping)?
        {
            return Err(Error::Conflict);
        }
    }
    Ok(())
}
async fn saved_plan(a: &mut Access, p: &Manifest) -> Result<()> {
    prerequisites(a, p).await?;
    let saved: Option<Value> =
        sqlx::query_scalar("SELECT manifest FROM memory_metrix_graph_imports WHERE binding_id=$1")
            .bind(a.scope.binding_id)
            .fetch_optional(&mut *a.tx)
            .await?;
    if saved.as_ref() != Some(&serde_json::to_value(p)?) {
        return Err(Error::Conflict);
    }
    Ok(())
}
async fn dependency(a: &mut Access, e: &Evidence) -> Result<()> {
    if e.lineages.len() > 200 || e.incarnations.len() > 200 {
        return Err(Error::Invalid);
    }
    let (r, sources) = match e.family.as_str() {
        "items" => {
            // Migration preserves soft-deleted historical evidence, while
            // actual erasure still denies access to scrubbed/fenced payloads.
            let stored:Stored=sqlx::query_as("SELECT id,lineage_id,revision,recorded_until,successor_id,payload FROM memory_item_versions WHERE tenant_id=$1 AND binding_id=$2 AND id=$3 AND payload IS NOT NULL")
                .bind(a.scope.tenant_id).bind(a.scope.binding_id).bind(&e.source_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
            let v = a.hydrate(stored).await?;
            (v.record, v.sources)
        }
        "candidates" => {
            let payload:Value=sqlx::query_scalar("SELECT payload FROM memory_write_candidates WHERE binding_id=$1 AND tenant_id=$2 AND id=$3 AND payload IS NOT NULL")
                .bind(a.scope.binding_id).bind(a.scope.tenant_id).bind(&e.source_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
            let c: Candidate = serde_json::from_value(payload)?;
            (c.proposal.record, c.proposal.sources)
        }
        _ => return Err(Error::Invalid),
    };
    a.authorize_record(&r)?;
    let lineages: BTreeSet<_> = r
        .lineage_parents
        .iter()
        .copied()
        .chain([r.lineage_id])
        .collect();
    let incarnations: BTreeSet<_> = sources.iter().map(|s| s.incarnation_id).collect();
    if r.revision != e.revision
        || r.lineage_id != e.lineage_id
        || r.sensitivity != e.sensitivity
        || r.applicability != e.applicability
        || lineages != e.lineages.iter().copied().collect()
        || incarnations != e.incarnations.iter().copied().collect()
    {
        return Err(Error::Conflict);
    }
    let erased:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1 AND (lineage_id=ANY($2) OR source_incarnation=ANY($3)))")
        .bind(a.scope.tenant_id).bind(&e.lineages).bind(&e.incarnations).fetch_one(&mut *a.tx).await?;
    if erased {
        return Err(Error::Conflict);
    }
    Ok(())
}
type References = BTreeSet<(String, String)>;
fn add_reference(out: &mut References, row: &Value, field: &str, family: &str) -> Result<()> {
    if !row[field].is_null() {
        out.insert((
            family.into(),
            row[field].as_str().ok_or(Error::Invalid)?.into(),
        ));
    }
    Ok(())
}
async fn history_row(a: &mut Access, relation: &str, id: &str) -> Result<Row> {
    let (payload, digest):(Value,Option<String>)=sqlx::query_as("SELECT payload,projection_sha256 FROM memory_metrix_graph_history WHERE binding_id=$1 AND relation=$2 AND source_id=$3 AND payload IS NOT NULL")
        .bind(a.scope.binding_id).bind(relation).bind(id).fetch_optional(&mut *a.tx).await?.ok_or(Error::Incomplete)?;
    let row: Row = serde_json::from_value(payload)?;
    if digest.as_deref() != Some(&sha256(&serde_json::to_vec(&row)?)) {
        return Err(Error::Conflict);
    }
    Ok(row)
}
async fn closure(a: &mut Access, row: &Row) -> Result<()> {
    let mut evidence = References::new();
    let mut dependencies = References::new();
    let mut links = serde_json::Map::new();
    match row.relation.as_str() {
        "memory_entities" => {
            // Derive the expected support from actual imported item/candidate
            // entity links and original edge endpoints, never caller claims.
            let refs:Vec<(String,String)>=sqlx::query_as("SELECT 'items',id FROM memory_item_versions WHERE binding_id=$1 AND payload->>'entity_id'=$2 UNION SELECT 'candidates',id FROM memory_write_candidates WHERE binding_id=$1 AND payload->'proposal'->'record'->>'entity_id'=$2 UNION SELECT 'items',payload->'original'->>'evidence_memory_item_id' FROM memory_metrix_graph_history WHERE binding_id=$1 AND relation='memory_graph_edges' AND (payload->'original'->>'source_entity_id'=$2 OR payload->'original'->>'target_entity_id'=$2) AND payload->'original'->>'evidence_memory_item_id' IS NOT NULL UNION SELECT 'candidates',payload->'original'->>'evidence_memory_candidate_id' FROM memory_metrix_graph_history WHERE binding_id=$1 AND relation='memory_graph_edges' AND (payload->'original'->>'source_entity_id'=$2 OR payload->'original'->>'target_entity_id'=$2) AND payload->'original'->>'evidence_memory_candidate_id' IS NOT NULL LIMIT 1001")
                .bind(a.scope.binding_id).bind(&row.source_id).fetch_all(&mut *a.tx).await?;
            if refs.len() > 1000 {
                return Err(Error::Incomplete);
            }
            evidence.extend(refs);
            dependencies = evidence.clone();
            let aliases:Vec<String>=sqlx::query_scalar("SELECT DISTINCT payload->'original'->>'alias' FROM memory_metrix_graph_history WHERE binding_id=$1 AND relation='memory_entity_aliases' AND payload->'original'->>'entity_id'=$2 LIMIT 1001")
                .bind(a.scope.binding_id).bind(&row.source_id).fetch_all(&mut *a.tx).await?;
            if aliases.len() > 1000 {
                return Err(Error::Incomplete);
            }
            let name = row.original["canonical_name"]
                .as_str()
                .ok_or(Error::Invalid)?;
            let names: Vec<_> = std::iter::once(name.to_string())
                .chain(
                    aliases
                        .into_iter()
                        .filter(|s| s != name)
                        .collect::<BTreeSet<_>>(),
                )
                .collect();
            if row.names.as_ref() != Some(&names) {
                return Err(Error::Conflict);
            }
        }
        "memory_entity_aliases" => {
            let id = row.original["entity_id"].as_str().ok_or(Error::Invalid)?;
            let entity = history_row(a, "memory_entities", id).await?;
            dependencies.extend(
                entity
                    .dependencies
                    .iter()
                    .map(|e| (e.family.clone(), e.source_id.clone())),
            );
            links.insert("entity_id".into(), json!(entity.native_id));
        }
        "memory_graph_retrieval_failures" => {
            add_reference(
                &mut evidence,
                &row.original,
                "source_memory_item_id",
                "items",
            )?;
            dependencies = evidence.clone();
        }
        "memory_graph_edges" => {
            add_reference(
                &mut evidence,
                &row.original,
                "evidence_memory_item_id",
                "items",
            )?;
            add_reference(
                &mut evidence,
                &row.original,
                "evidence_memory_candidate_id",
                "candidates",
            )?;
            dependencies = evidence.clone();
            let failure = history_row(
                a,
                "memory_graph_retrieval_failures",
                row.original["justification_failure_id"]
                    .as_str()
                    .ok_or(Error::Invalid)?,
            )
            .await?;
            add_reference(
                &mut dependencies,
                &failure.original,
                "source_memory_item_id",
                "items",
            )?;
            links.insert("justification_failure_id".into(), json!(failure.native_id));
            for field in ["source_entity_id", "target_entity_id"] {
                let entity = history_row(
                    a,
                    "memory_entities",
                    row.original[field].as_str().ok_or(Error::Invalid)?,
                )
                .await?;
                links.insert(field.into(), json!(entity.native_id));
            }
            let successor = if let Some(id) = row.original["superseded_by_edge_id"].as_str() {
                Some(history_row(a, "memory_graph_edges", id).await?.native_id)
            } else {
                None
            };
            links.insert("superseded_by_edge_id".into(), json!(successor));
        }
        _ => return Err(Error::Invalid),
    }
    let actual_refs: References = row
        .evidence
        .iter()
        .map(|e| (e.family.clone(), e.source_id.clone()))
        .collect();
    let actual_deps: References = row
        .dependencies
        .iter()
        .map(|e| (e.family.clone(), e.source_id.clone()))
        .collect();
    if evidence != actual_refs
        || dependencies != actual_deps
        || actual_refs.len() != row.evidence.len()
        || actual_deps.len() != row.dependencies.len()
        || Value::Object(links) != row.links
    {
        return Err(Error::Conflict);
    }
    for e in &row.dependencies {
        dependency(a, e).await?;
    }
    Ok(())
}
impl ItemStore {
    pub async fn begin_metrix_graph(&self, s: &Scope, f: &Fence, p: &Manifest) -> Result<()> {
        p.validate(s, f)?;
        let mut a = self.migration_access(s, f, p).await?;
        prerequisites(&mut a, p).await?;
        let saved: Option<Value> = sqlx::query_scalar(
            "SELECT manifest FROM memory_metrix_graph_imports WHERE binding_id=$1",
        )
        .bind(s.binding_id)
        .fetch_optional(&mut *a.tx)
        .await?;
        let value = serde_json::to_value(p)?;
        if let Some(saved) = saved {
            if saved != value {
                return Err(Error::Conflict);
            }
        } else {
            sqlx::query(
                "INSERT INTO memory_metrix_graph_imports(binding_id,manifest) VALUES($1,$2)",
            )
            .bind(s.binding_id)
            .bind(value)
            .execute(&mut *a.tx)
            .await?;
        }
        a.commit().await
    }
    pub async fn import_metrix_graph_row(
        &self,
        s: &Scope,
        f: &Fence,
        p: &Manifest,
        raw: &str,
    ) -> Result<()> {
        p.validate(s, f)?;
        if raw.len() > 16 * 1024 * 1024 {
            return Err(Error::Invalid);
        }
        let row: Row = serde_json::from_str(raw)?;
        let receipt = p
            .rows
            .iter()
            .find(|r| r.native_id == row.native_id)
            .ok_or(Error::Invalid)?;
        if receipt.relation != row.relation
            || receipt.source_id != row.source_id
            || receipt.sha256 != sha256(raw.as_bytes())
            || !hash(&row.sha256)
            || row.original["id"] != row.source_id
            || row.original["owner_id"] != s.upstream_owner_id
            || row.original["scope_type"] != s.scope_type
            || row.original["scope_id"] != s.upstream_project_id
            || row.dependencies.len() > 1000
            || row.evidence.len() > 1000
        {
            return Err(Error::Invalid);
        }
        let mut a = self.migration_access(s, f, p).await?;
        saved_plan(&mut a, p).await?;
        let mut lineages = BTreeSet::new();
        let mut incarnations = BTreeSet::new();
        let mut sensitivities = BTreeSet::new();
        for e in &row.dependencies {
            dependency(&mut a, e).await?;
            lineages.extend(e.lineages.iter().copied());
            incarnations.extend(e.incarnations.iter().copied());
            sensitivities.insert(e.sensitivity.clone());
        }
        for e in &row.evidence {
            if !row.dependencies.contains(e) {
                return Err(Error::Invalid);
            }
        }
        // An orphan's disclosure class cannot be inferred from missing evidence.
        if sensitivities.is_empty() {
            sensitivities.insert("sensitive".into());
        }
        if sensitivities.iter().any(|v| !s.sensitivities.contains(v)) {
            return Err(Error::Denied);
        }
        let payload = serde_json::to_value(&row)?;
        let saved:Option<(Option<Value>,Option<String>)>=sqlx::query_as("SELECT payload,sha256 FROM memory_metrix_graph_history WHERE binding_id=$1 AND native_id=$2")
            .bind(s.binding_id).bind(row.native_id).fetch_optional(&mut *a.tx).await?;
        if let Some((saved, digest)) = saved {
            if saved.as_ref() != Some(&payload) || digest.as_deref() != Some(&receipt.sha256) {
                return Err(Error::Conflict);
            }
        } else {
            sqlx::query("INSERT INTO memory_metrix_graph_history(binding_id,tenant_id,native_id,relation,source_id,sha256,payload,lineages,incarnations,sensitivities,projection_sha256) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)")
                .bind(s.binding_id).bind(s.tenant_id).bind(row.native_id).bind(&row.relation).bind(&row.source_id).bind(&receipt.sha256).bind(payload)
                .bind(lineages.into_iter().collect::<Vec<_>>()).bind(incarnations.into_iter().collect::<Vec<_>>()).bind(sensitivities.into_iter().collect::<Vec<_>>())
                .bind(sha256(&serde_json::to_vec(&row)?))
                .execute(&mut *a.tx).await?;
            a.advance().await?;
        }
        a.commit().await
    }
    pub async fn finish_metrix_graph(&self, s: &Scope, f: &Fence, p: &Manifest) -> Result<()> {
        p.validate(s, f)?;
        let mut a = self.migration_access(s, f, p).await?;
        verify_complete(&mut a, p).await?;
        sqlx::query("UPDATE memory_metrix_graph_imports SET completed=true WHERE binding_id=$1")
            .bind(s.binding_id)
            .execute(&mut *a.tx)
            .await?;
        a.commit().await
    }
}

pub(super) async fn verify_complete(a: &mut Access, p: &Manifest) -> Result<()> {
    p.validate(&a.scope, &a.fence)?;
    let s = a.scope.clone();
    saved_plan(a, p).await?;
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_metrix_graph_history WHERE binding_id=$1")
            .bind(s.binding_id)
            .fetch_one(&mut *a.tx)
            .await?;
    if count != p.rows.len() as i64 {
        return Err(Error::Incomplete);
    }
    for r in &p.rows {
        let (digest,projection,payload):(Option<String>,Option<String>,Option<Value>)=sqlx::query_as("SELECT sha256,projection_sha256,payload FROM memory_metrix_graph_history WHERE binding_id=$1 AND native_id=$2")
                .bind(s.binding_id).bind(r.native_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::Incomplete)?;
        let row: Row = serde_json::from_value(payload.ok_or(Error::Conflict)?)?;
        if digest.as_deref() != Some(&r.sha256)
            || projection.as_deref() != Some(&sha256(&serde_json::to_vec(&row)?))
        {
            return Err(Error::Conflict);
        }
        closure(a, &row).await?;
    }
    Ok(())
}
