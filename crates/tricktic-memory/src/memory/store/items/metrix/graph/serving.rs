//! Deterministic serving projection of the verified, inactive source snapshot.
use super::*;
use crate::memory::{graph as graph_store, jobs};
use memory_protocol::memory::jobs::{Purpose, Reference, SourceRef};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServingResult {
    pub entities: usize,
    pub relations: usize,
    pub history_only: usize,
}
fn active(row: &Row) -> bool {
    row.original["deleted_at"].is_null()
        && row.original["archived_at"].is_null()
        && (row.relation != "memory_entities" || row.original["status"] == "active")
}
fn names(row: &Row) -> Result<Vec<String>> {
    let names = row.names.as_ref().ok_or(Error::Invalid)?;
    if names.is_empty() || names.len() > 50 {
        return Err(Error::Invalid);
    }
    for name in names {
        if name.trim().is_empty()
            || name.chars().count() > 240
            || crate::memory::domain::raw_secret_signal(name).is_some()
        {
            return Err(Error::Invalid);
        }
    }
    Ok(names.clone())
}
type StoredEntity = (Uuid, Uuid, String, String, Option<Uuid>);
async fn entity(a: &mut Access, row: &Row) -> Result<()> {
    let names = names(row)?;
    let kind = row.original["kind"].as_str().ok_or(Error::Invalid)?;
    if !graph_store::KINDS.contains(&kind) {
        return Err(Error::Invalid);
    }
    let saved: Option<StoredEntity> = sqlx::query_as(
        "SELECT binding_id,applicability_key,kind,canonical_name,merged_into FROM memory_graph_entities WHERE id=$1")
        .bind(row.native_id).fetch_optional(&mut *a.tx).await?;
    if let Some(value) = saved {
        if value
            != (
                a.scope.binding_id,
                a.scope.binding_id,
                kind.into(),
                names[0].clone(),
                None,
            )
        {
            return Err(Error::Conflict);
        }
    } else {
        sqlx::query("INSERT INTO memory_graph_entities(id,binding_id,applicability_key,kind,canonical_name,normalized_name) VALUES($1,$2,$2,$3,$4,$5)")
            .bind(row.native_id).bind(a.scope.binding_id).bind(kind).bind(&names[0])
            .bind(format!("metrix-{}",row.native_id)).execute(&mut *a.tx).await?;
    }
    Ok(())
}
async fn supported(a: &mut Access, e: &Evidence) -> Result<bool> {
    let Some(incarnation) = e.incarnations.first().copied() else {
        return Ok(false);
    };
    // Use the same current-source checks as graph extraction. The converter's
    // potentially_serving hint is never an authority decision.
    let r = Reference {
        scope: a.scope.clone(),
        fence: a.fence.clone(),
        egress_revision: 0,
        workspace_id: None,
        observation_id: None,
        purpose: Purpose::Management,
        sources: vec![SourceRef {
            family: e.family.clone(),
            id: e.source_id.clone(),
            revision: e.revision,
            lineage: e.lineage_id,
            incarnation,
        }],
    };
    // Imported evidence keeps its full Metrix original, so it can exceed the
    // graph-extraction model-input bound; usability needs every other check.
    match graph_store::load_current(&mut a.tx, &r).await {
        Ok(_) => Ok(true),
        Err(jobs::Error::Denied | jobs::Error::NotFound) => Ok(false),
        Err(jobs::Error::Invalid) => Err(Error::Invalid),
        Err(_) => Err(Error::Unavailable),
    }
}
fn evidence_id(s: &Scope, row: &Row, e: &Evidence) -> Uuid {
    stable_id(
        "graph_serving_evidence",
        &s.upstream_owner_id,
        &json!([s.binding_id, row.native_id, e.family, e.source_id]).to_string(),
    )
}
async fn evidence(
    a: &mut Access,
    row: &Row,
    e: &Evidence,
    required: &[Uuid],
    dependencies: &[Evidence],
) -> Result<Uuid> {
    let id = evidence_id(&a.scope, row, e);
    let incarnation = *e.incarnations.first().ok_or(Error::Invalid)?;
    let lineages: Vec<_> = dependencies
        .iter()
        .flat_map(|e| e.lineages.iter().copied())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let incarnations: Vec<_> = dependencies
        .iter()
        .flat_map(|e| e.incarnations.iter().copied())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let sensitivities: Vec<_> = dependencies
        .iter()
        .map(|e| e.sensitivity.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let expected = json!({"binding":a.scope.binding_id,"tenant":a.scope.tenant_id,"family":e.family,"source":e.source_id,
        "revision":e.revision,"lineage":e.lineage_id,"incarnation":incarnation,"sensitivity":e.sensitivity,
        "lineages":lineages,"incarnations":incarnations,"origin":row.native_id,"required":required,"sensitivities":sensitivities});
    sqlx::query("INSERT INTO memory_graph_evidence(id,binding_id,tenant_id,family,source_id,revision,lineage,incarnation,sensitivity,applicability_key,lineages,incarnations,migration_origin,required_evidence,migration_sensitivities) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$2,$10,$11,$12,$13,$14) ON CONFLICT DO NOTHING")
        .bind(id).bind(a.scope.binding_id).bind(a.scope.tenant_id).bind(&e.family).bind(&e.source_id)
        .bind(e.revision).bind(e.lineage_id).bind(incarnation).bind(&e.sensitivity).bind(&lineages).bind(&incarnations)
        .bind(row.native_id).bind(required).bind(&sensitivities).execute(&mut *a.tx).await?;
    let actual:Value=sqlx::query_scalar("SELECT jsonb_build_object('binding',binding_id,'tenant',tenant_id,'family',family,'source',source_id,'revision',revision,'lineage',lineage,'incarnation',incarnation,'sensitivity',sensitivity,'lineages',lineages,'incarnations',incarnations,'origin',migration_origin,'required',required_evidence,'sensitivities',migration_sensitivities) FROM memory_graph_evidence WHERE id=$1 AND applicability_key=binding_id AND observation_id IS NULL AND job_id IS NULL")
        .bind(id).fetch_optional(&mut *a.tx).await?.ok_or(Error::Conflict)?;
    if actual != expected {
        return Err(Error::Conflict);
    }
    Ok(id)
}
async fn membership(a: &mut Access, row: &Row, evidence: Uuid) -> Result<()> {
    entity(a, row).await?;
    let names = json!(names(row)?);
    sqlx::query("INSERT INTO memory_graph_memberships(entity_id,evidence_id,names) VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
        .bind(row.native_id).bind(evidence).bind(&names).execute(&mut *a.tx).await?;
    let saved: Value = sqlx::query_scalar(
        "SELECT names FROM memory_graph_memberships WHERE entity_id=$1 AND evidence_id=$2",
    )
    .bind(row.native_id)
    .bind(evidence)
    .fetch_one(&mut *a.tx)
    .await?;
    if saved != names {
        return Err(Error::Conflict);
    }
    Ok(())
}
impl ItemStore {
    /// Bounded row transaction; exact replay cannot replace existing graph state.
    pub async fn materialize_metrix_graph_row(
        &self,
        s: &Scope,
        f: &Fence,
        p: &Manifest,
        id: Uuid,
    ) -> Result<ServingResult> {
        p.validate(s, f)?;
        let receipt = p
            .rows
            .iter()
            .find(|r| r.native_id == id)
            .ok_or(Error::Invalid)?;
        let mut a = self.migration_access(s, f, p).await?;
        saved_plan(&mut a, p).await?;
        let complete: bool = sqlx::query_scalar(
            "SELECT completed FROM memory_metrix_graph_imports WHERE binding_id=$1",
        )
        .bind(s.binding_id)
        .fetch_one(&mut *a.tx)
        .await?;
        if !complete {
            return Err(Error::Incomplete);
        }
        let row = history_row(&mut a, &receipt.relation, &receipt.source_id).await?;
        let digest:Option<String>=sqlx::query_scalar("SELECT projection_sha256 FROM memory_metrix_graph_history WHERE binding_id=$1 AND native_id=$2")
            .bind(s.binding_id).bind(id).fetch_one(&mut *a.tx).await?;
        if digest.as_deref() != Some(&sha256(&serde_json::to_vec(&row)?)) {
            return Err(Error::Conflict);
        }
        closure(&mut a, &row).await?;
        let before: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_graph_evidence WHERE binding_id=$1 AND migration_origin=$2")
            .bind(s.binding_id).bind(row.native_id).fetch_one(&mut *a.tx).await?;
        let mut result = ServingResult::default();
        match row.relation.as_str() {
            "memory_entities" if active(&row) => {
                for e in &row.evidence {
                    if supported(&mut a, e).await? {
                        let id = evidence_id(s, &row, e);
                        evidence(&mut a, &row, e, &[id], &row.dependencies).await?;
                        membership(&mut a, &row, id).await?;
                        result.entities = 1;
                    }
                }
                if result.entities == 0 {
                    result.history_only = 1;
                }
            }
            "memory_graph_edges" if active(&row) => {
                let now = OffsetDateTime::now_utc();
                let start = timestamp(row.original["valid_from"].as_str().ok_or(Error::Invalid)?)?
                    .max(timestamp(
                        row.original["recorded_at"].as_str().ok_or(Error::Invalid)?,
                    )?);
                let end = ["valid_until", "recorded_until"]
                    .into_iter()
                    .filter_map(|k| row.original[k].as_str())
                    .map(timestamp)
                    .collect::<std::result::Result<Vec<_>, _>>()?
                    .into_iter()
                    .min();
                let mut usable =
                    !row.evidence.is_empty() && start <= now && end.is_none_or(|end| end > now);
                for e in &row.dependencies {
                    if !supported(&mut a, e).await? {
                        usable = false;
                    }
                }
                let left = history_row(
                    &mut a,
                    "memory_entities",
                    row.original["source_entity_id"]
                        .as_str()
                        .ok_or(Error::Invalid)?,
                )
                .await?;
                let right = history_row(
                    &mut a,
                    "memory_entities",
                    row.original["target_entity_id"]
                        .as_str()
                        .ok_or(Error::Invalid)?,
                )
                .await?;
                if usable && active(&left) && active(&right) {
                    let kind = row.original["relation_kind"]
                        .as_str()
                        .ok_or(Error::Invalid)?;
                    let confidence = row.original["confidence"].as_str().ok_or(Error::Invalid)?;
                    if !graph_store::RELATIONS.contains(&kind)
                        || !["confirmed", "likely", "uncertain", "outdated"].contains(&confidence)
                    {
                        return Err(Error::Invalid);
                    }
                    let required: Vec<_> = row
                        .dependencies
                        .iter()
                        .map(|e| evidence_id(s, &row, e))
                        .collect();
                    let dependencies: Vec<_> = row
                        .dependencies
                        .iter()
                        .chain(&left.dependencies)
                        .chain(&right.dependencies)
                        .cloned()
                        .collect();
                    for dep in &dependencies {
                        dependency(&mut a, dep).await?;
                    }
                    for e in &row.dependencies {
                        evidence(&mut a, &row, e, &required, &dependencies).await?;
                    }
                    let support = evidence_id(s, &row, &row.evidence[0]);
                    membership(&mut a, &left, support).await?;
                    membership(&mut a, &right, support).await?;
                    let provenance = json!({"contract":VERSION,"source_edge_id":row.source_id,"history_id":row.native_id,
                        "source_snapshot":p.snapshot_id,"trust_tier":"derived_untrusted"});
                    sqlx::query("INSERT INTO memory_graph_relations(id,source_entity_id,target_entity_id,evidence_id,relation_kind,confidence,valid_from,valid_until,provenance) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9) ON CONFLICT DO NOTHING")
                        .bind(row.native_id).bind(left.native_id).bind(right.native_id).bind(support).bind(kind).bind(confidence).bind(start).bind(end).bind(&provenance).execute(&mut *a.tx).await?;
                    let matches:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_graph_relations WHERE id=$1 AND source_entity_id=$2 AND target_entity_id=$3 AND evidence_id=$4 AND relation_kind=$5 AND confidence=$6 AND valid_from=$7 AND valid_until IS NOT DISTINCT FROM $8 AND provenance=$9)")
                        .bind(row.native_id).bind(left.native_id).bind(right.native_id).bind(support).bind(kind).bind(confidence).bind(start).bind(end).bind(&provenance).fetch_one(&mut *a.tx).await?;
                    if !matches {
                        return Err(Error::Conflict);
                    }
                    result.relations = 1;
                } else {
                    result.history_only = 1;
                }
            }
            _ => {
                result.history_only = 1;
            }
        }
        let after: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_graph_evidence WHERE binding_id=$1 AND migration_origin=$2")
            .bind(s.binding_id).bind(row.native_id).fetch_one(&mut *a.tx).await?;
        if after != before {
            a.advance().await?;
        }
        a.commit().await?;
        Ok(result)
    }
}
