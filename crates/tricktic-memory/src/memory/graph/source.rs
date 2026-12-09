use super::*;
use crate::memory::{
    candidates::Candidate,
    domain::{
        policy::{applicable, Selection},
        Applicability,
    },
    ports::Sources,
};
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(in crate::memory) struct Evidence {
    pub reference: SourceRef,
    pub record: Record,
    pub names: Vec<EntityInput>,
    pub incarnations: Vec<Uuid>,
}

pub(in crate::memory) async fn load(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
) -> jobs::Result<Vec<Evidence>> {
    let out = load_current(tx, r).await?;
    // Bounded model input for graph extraction.
    if serde_json::to_vec(&out)?.len() > 24000 {
        return Err(jobs::Error::Invalid);
    }
    Ok(out)
}
/// Every current-source check of `load`, without the model-input size bound:
/// for callers that only decide whether evidence is still usable.
pub(in crate::memory) async fn load_current(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
) -> jobs::Result<Vec<Evidence>> {
    if r.sources.is_empty() || r.sources.len() > 10 {
        return Err(jobs::Error::Invalid);
    }
    let mut out = vec![];
    let mut seen = BTreeSet::new();
    for src in &r.sources {
        if !seen.insert(src.id.clone()) {
            return Err(jobs::Error::Invalid);
        }
        let erased:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1 AND (lineage_id=$2 OR source_incarnation=$3))")
            .bind(r.scope.tenant_id).bind(src.lineage).bind(src.incarnation).fetch_one(&mut **tx).await?;
        if erased {
            return Err(jobs::Error::Denied);
        }
        let mut incarnations = vec![src.incarnation];
        let record = match src.family.as_str() {
            "items" => {
                let value:Value=sqlx::query_scalar("SELECT v.payload FROM memory_item_versions v JOIN memory_item_sources s ON s.tenant_id=v.tenant_id AND s.item_id=v.id WHERE v.binding_id=$1 AND v.tenant_id=$2 AND v.id=$3 AND v.lineage_id=$4 AND v.revision=$5 AND v.is_latest AND v.status='active' AND v.payload IS NOT NULL AND v.sensitivity=ANY($6) AND s.incarnation_id=$7 AND s.payload IS NOT NULL AND coalesce(s.payload->>'revoked','false')<>'true' AND coalesce(s.payload->'metadata'->>'revoked','false')<>'true' AND s.payload->>'deleted_at' IS NULL FOR SHARE OF v,s")
                    .bind(r.scope.binding_id).bind(r.scope.tenant_id).bind(&src.id).bind(src.lineage).bind(src.revision).bind(&r.scope.sensitivities).bind(src.incarnation).fetch_optional(&mut **tx).await?.ok_or(jobs::Error::Denied)?;
                serde_json::from_value(value)?
            }
            "candidates" => {
                let value:Value=sqlx::query_scalar("SELECT c.payload FROM memory_write_candidates c LEFT JOIN memory_write_admissions a ON a.id=c.admission_id WHERE c.binding_id=$1 AND c.tenant_id=$2 AND c.id=$3 AND c.revision=$4 AND c.payload IS NOT NULL AND c.sensitivity=ANY($5) AND (c.admission_id IS NULL OR (a.fence=$6 AND a.revoked_at IS NULL AND NOT a.excluded AND a.expires_at>clock_timestamp())) FOR SHARE OF c")
                    .bind(r.scope.binding_id).bind(r.scope.tenant_id).bind(&src.id).bind(src.revision).bind(&r.scope.sensitivities).bind(json!(r.fence)).fetch_optional(&mut **tx).await?.ok_or(jobs::Error::Denied)?;
                let c: Candidate = serde_json::from_value(value)?;
                if c.proposal.record.lineage_id != src.lineage
                    || !c
                        .proposal
                        .sources
                        .iter()
                        .any(|s| s.incarnation_id == src.incarnation)
                {
                    return Err(jobs::Error::Denied);
                }
                incarnations = c
                    .proposal
                    .sources
                    .iter()
                    .map(|s| s.incarnation_id)
                    .collect();
                for s in &c.proposal.sources {
                    if s.extensions.get("revoked") == Some(&json!(true))
                        || s.metadata["revoked"] == true
                        || s.metadata["deleted_at"].is_string()
                    {
                        return Err(jobs::Error::Denied);
                    }
                    let erased:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1 AND (lineage_id=ANY($2) OR source_incarnation=$3))").bind(r.scope.tenant_id).bind(&c.proposal.record.lineage_parents).bind(s.incarnation_id).fetch_one(&mut **tx).await?;
                    if erased {
                        return Err(jobs::Error::Denied);
                    }
                }
                c.proposal.record
            }
            _ => return Err(jobs::Error::Unavailable),
        };
        if record.scope_type != r.scope.scope_type
            || record.scope_id != r.scope.upstream_project_id
            || !r.scope.sensitivities.contains(&record.sensitivity)
            || !applicable(
                &record,
                &Selection {
                    business_context_id: crate::memory::domain::policy::business_context(&r.scope),
                    workspace_id: r.workspace_id,
                    observation_id: r.observation_id,
                    include_historical_workspaces: false,
                },
            )
            || record.deleted_at.is_some()
            || record.status != "active"
            || domain::timestamp(&record.valid_from).map_or(true, |t| t > OffsetDateTime::now_utc())
            || [&record.valid_until, &record.expires_at].iter().any(|t| {
                t.as_deref().is_some_and(|s| {
                    domain::timestamp(s).map_or(true, |t| t <= OffsetDateTime::now_utc())
                })
            })
            || matches!(&record.applicability,Applicability::Project{repository_id} if Some(*repository_id)!=r.scope.repository_id)
            || matches!(&record.applicability,Applicability::Workspace{observation} if Some(observation.repository_id)!=r.scope.repository_id)
            || record.content.len() > 16384
            || domain::raw_secret_signal(&record.content).is_some()
            || domain::raw_secret_signal(&record.title).is_some()
        {
            return Err(jobs::Error::Denied);
        }
        let fenced: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1 AND (lineage_id=ANY($2) OR source_incarnation=ANY($3)))")
            .bind(r.scope.tenant_id).bind(record.lineage_parents.iter().copied().chain([src.lineage]).collect::<Vec<_>>()).bind(&incarnations).fetch_one(&mut **tx).await?;
        if fenced {
            return Err(jobs::Error::Denied);
        }
        out.push(Evidence {
            reference: src.clone(),
            record,
            names: vec![],
            incarnations,
        });
    }
    Ok(out)
}
pub struct CandidateSources;
#[async_trait::async_trait]
impl Sources for CandidateSources {
    async fn validate(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        r: &Reference,
        s: &SourceRef,
    ) -> jobs::Result<()> {
        let mut r = r.clone();
        r.sources = vec![s.clone()];
        load(tx, &r).await?;
        Ok(())
    }
}
