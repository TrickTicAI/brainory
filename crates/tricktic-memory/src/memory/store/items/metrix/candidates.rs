//! Current-source D2 history, admitted only after its exact D1 projection.
use super::*;
use crate::memory::candidates::Candidate;

pub const VERSION: &str = "tricktic.memory.metrix_candidates.v1";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub candidate_id: String,
    pub lineage_id: Uuid,
    pub reviews: i64,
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
    pub groups: Vec<Receipt>,
    pub production_ready: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Review {
    pub id: Uuid,
    pub actor_id: Uuid,
    pub action: String,
    pub payload: Value,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Group {
    pub candidate: Candidate,
    pub reviews: Vec<Review>,
}
impl Manifest {
    fn validate(&self, scope: &Scope, fence: &Fence) -> Result<()> {
        if self.contract_version != VERSION || self.groups.len() > 100_000 {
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
        .validate(scope, fence)?;
        let mut ids = std::collections::BTreeSet::new();
        for g in &self.groups {
            if g.candidate_id.is_empty()
                || g.candidate_id.len() > 256
                || !ids.insert(&g.candidate_id)
                || g.lineage_id
                    != stable_id("candidate", &self.mapping.source_owner, &g.candidate_id)
                || !(0..=200).contains(&g.reviews)
                || !hash(&g.sha256)
            {
                return Err(Error::Invalid);
            }
        }
        Ok(())
    }
}
async fn item_plan(a: &mut Access, plan: &Manifest) -> Result<()> {
    let saved: Option<Value> = sqlx::query_scalar(
        "SELECT manifest FROM memory_metrix_imports WHERE binding_id=$1 AND completed",
    )
    .bind(a.scope.binding_id)
    .fetch_optional(&mut *a.tx)
    .await?;
    let saved: super::Manifest = serde_json::from_value(saved.ok_or(Error::Incomplete)?)?;
    if saved.source_head != plan.source_head
        || saved.source_manifest_sha256 != plan.source_manifest_sha256
        || saved.snapshot_id != plan.snapshot_id
        || saved.mapping != plan.mapping
    {
        return Err(Error::Conflict);
    }
    Ok(())
}
async fn saved_plan(a: &mut Access, plan: &Manifest) -> Result<bool> {
    item_plan(a, plan).await?;
    let saved: Option<(Value, bool)> = sqlx::query_as(
        "SELECT manifest,completed FROM memory_metrix_candidate_imports WHERE binding_id=$1",
    )
    .bind(a.scope.binding_id)
    .fetch_optional(&mut *a.tx)
    .await?;
    let (saved, completed) = saved.ok_or(Error::NotFound)?;
    if saved != serde_json::to_value(plan)? {
        return Err(Error::Conflict);
    }
    Ok(completed)
}
fn fingerprint(group: &Group) -> Result<String> {
    let mut group = group.clone();
    group.reviews.sort_by_key(|r| r.id);
    Ok(sha256(&serde_json::to_vec(&group)?))
}
async fn actual(a: &mut Access, id: &str) -> Result<Group> {
    type CandidateRow = (Option<Value>, i64, String, Option<String>, bool);
    let row: Option<CandidateRow> = sqlx::query_as("SELECT payload,revision,status,result_id,owner_action_required FROM memory_write_candidates WHERE binding_id=$1 AND id=$2")
        .bind(a.scope.binding_id).bind(id).fetch_optional(&mut *a.tx).await?;
    let (payload, revision, status, result_id, owner_required) = row.ok_or(Error::Conflict)?;
    let mut candidate: Candidate = serde_json::from_value(payload.ok_or(Error::Conflict)?)?;
    candidate.revision = revision;
    candidate.status = status;
    candidate.result_id = result_id;
    candidate.owner_required = owner_required;
    a.authorize_record(&candidate.proposal.record)?;
    let rows: Vec<(Uuid,Uuid,String,Option<Value>,OffsetDateTime)> = sqlx::query_as("SELECT id,actor_id,action,payload,created_at FROM memory_write_reviews WHERE candidate_id=$1 ORDER BY id LIMIT 201")
        .bind(id).fetch_all(&mut *a.tx).await?;
    if rows.len() > 200 {
        return Err(Error::Incomplete);
    }
    let reviews = rows
        .into_iter()
        .map(|(id, actor_id, action, payload, created_at)| {
            Ok(Review {
                id,
                actor_id,
                action,
                payload: payload.ok_or(Error::Conflict)?,
                created_at,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Group { candidate, reviews })
}
impl ItemStore {
    pub async fn begin_metrix_candidates(
        &self,
        scope: &Scope,
        fence: &Fence,
        plan: &Manifest,
    ) -> Result<()> {
        plan.validate(scope, fence)?;
        let mut a = self.migration_access(scope, fence, plan).await?;
        item_plan(&mut a, plan).await?;
        let saved: Option<Value> = sqlx::query_scalar(
            "SELECT manifest FROM memory_metrix_candidate_imports WHERE binding_id=$1",
        )
        .bind(scope.binding_id)
        .fetch_optional(&mut *a.tx)
        .await?;
        let value = serde_json::to_value(plan)?;
        if let Some(saved) = saved {
            if saved != value {
                return Err(Error::Conflict);
            }
        } else {
            let occupied: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM memory_write_candidates WHERE binding_id=$1)",
            )
            .bind(scope.binding_id)
            .fetch_one(&mut *a.tx)
            .await?;
            if occupied {
                return Err(Error::Conflict);
            }
            sqlx::query(
                "INSERT INTO memory_metrix_candidate_imports(binding_id,manifest) VALUES($1,$2)",
            )
            .bind(scope.binding_id)
            .bind(value)
            .execute(&mut *a.tx)
            .await?;
        }
        a.commit().await
    }
    pub async fn import_metrix_candidate(
        &self,
        scope: &Scope,
        fence: &Fence,
        plan: &Manifest,
        raw: &str,
    ) -> Result<()> {
        plan.validate(scope, fence)?;
        if raw.len() > 16 * 1024 * 1024 {
            return Err(Error::Invalid);
        }
        let group: Group = serde_json::from_str(raw)?;
        let c = &group.candidate;
        let r = &c.proposal.record;
        let expected = plan
            .groups
            .iter()
            .find(|g| g.candidate_id == c.id)
            .ok_or(Error::Invalid)?;
        let original = r.extensions.get("metrix_candidate").ok_or(Error::Invalid)?;
        let owner = &plan.mapping.source_owner;
        if expected.sha256 != sha256(raw.as_bytes())
            || expected.reviews != group.reviews.len() as i64
            || c.revision != 1
            || !c.owner_required
            || c.proposal.admission_id.is_some()
            || c.proposal.forget
            || !matches!(
                c.status.as_str(),
                "pending" | "deferred" | "promoted" | "merged" | "rejected" | "deleted"
            )
            || r.lineage_id != expected.lineage_id
            || r.id != format!("mem_{}", stable_id("candidate_item", owner, &c.id))
            || r.originating_candidate_id.as_deref() != Some(c.id.as_str())
            || r.revision != 1
            || r.policy_epochs != plan.mapping.policy_epochs
            || r.scope_type != plan.mapping.source_scope_type
            || r.scope_id != plan.mapping.source_scope_id
            || c.proposal.sources.len() > 200
            || original["id"] != c.id
            || original["owner_id"] != *owner
            || original["status"] != c.status
            || (matches!(c.status.as_str(), "promoted" | "merged") && c.result_id.is_none())
            || (matches!(c.status.as_str(), "pending" | "deferred") && c.result_id.is_some())
            || (c.status == "deleted") != (r.status == "deleted" && r.deleted_at.is_some())
            || original["scope_type"] != r.scope_type
            || original["scope_id"] != r.scope_id
            || original["proposed_by_actor_type"] != r.created_by_actor_type
            || original["proposed_by_actor_id"].as_str() != r.created_by_actor_id.as_deref()
            || (r.provenance_completeness != Completeness::Verified
                && r.applicability != Applicability::Quarantine
                && !super::scope_served(r))
            || r.extensions
                .get("metrix_source_sha256")
                .and_then(Value::as_str)
                .is_none_or(|s| !hash(s))
        {
            return Err(Error::Invalid);
        }
        r.validate()?;
        super::operational::validate(r, &c.id, true, &plan.mapping.source_owner)?;
        let mut a = self.migration_access(scope, fence, plan).await?;
        let complete = saved_plan(&mut a, plan).await?;
        let deleted:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_metrix_tombstones WHERE source_owner=$1 AND object_type='memory_candidate' AND object_id=$2)")
            .bind(&scope.upstream_owner_id).bind(&c.id).fetch_one(&mut *a.tx).await?;
        if deleted {
            return Err(Error::Conflict);
        }
        a.authorize_record(r)?;
        let mut lineages = r.lineage_parents.clone();
        lineages.push(r.lineage_id);
        let source_ids: Vec<_> = c
            .proposal
            .sources
            .iter()
            .map(|s| s.incarnation_id)
            .collect();
        a.check_write_fences(&lineages, &source_ids).await?;
        for source in &c.proposal.sources {
            if source.incarnation_id != stable_id("source", owner, &source.id) {
                return Err(Error::Invalid);
            }
        }
        for parent in &r.lineage_parents {
            let present:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_metrix_import_groups WHERE binding_id=$1 AND lineage_id=$2)")
                .bind(scope.binding_id).bind(parent).fetch_one(&mut *a.tx).await?;
            if !present {
                return Err(Error::Incomplete);
            }
        }
        let mut result_lineages = std::collections::BTreeSet::new();
        // Metrix sometimes promoted one candidate into several memories; the
        // converter names the newest as the result and keeps the others here.
        let additional: Vec<String> = match r.extensions.get("metrix_additional_results") {
            None => vec![],
            Some(Value::Array(ids)) if ids.len() <= 100 => ids
                .iter()
                .map(|v| v.as_str().map(str::to_owned).ok_or(Error::Invalid))
                .collect::<Result<_>>()?,
            Some(_) => return Err(Error::Invalid),
        };
        for id in c
            .result_id
            .iter()
            .chain(additional.iter())
            .chain(c.proposal.target.iter().map(|t| &t.id))
        {
            let saved:Option<(i64,Uuid)>=sqlx::query_as("SELECT revision,lineage_id FROM memory_item_versions WHERE binding_id=$1 AND id=$2 AND payload IS NOT NULL")
                .bind(scope.binding_id).bind(id).fetch_optional(&mut *a.tx).await?;
            let (revision, lineage) = saved.ok_or(Error::Incomplete)?;
            if c.result_id.as_ref() == Some(id) || additional.contains(id) {
                result_lineages.insert(lineage);
            }
            if !r.lineage_parents.contains(&lineage)
                || c.proposal
                    .target
                    .as_ref()
                    .is_some_and(|t| t.id == *id && t.revision != revision)
            {
                return Err(Error::Invalid);
            }
        }
        let mut review_ids = std::collections::BTreeSet::new();
        for review in &group.reviews {
            let source = &review.payload["metrix_review"];
            let original_id = source["id"].as_str().ok_or(Error::Invalid)?;
            let actor = format!(
                "{}:{}",
                source["reviewer_actor_type"]
                    .as_str()
                    .ok_or(Error::Invalid)?,
                source["reviewer_actor_id"].as_str().unwrap_or("")
            );
            if !review_ids.insert(review.id)
                || review.id != stable_id("review", owner, original_id)
                || review.actor_id != stable_id("actor", owner, &actor)
                || source["owner_id"] != *owner
                || source["memory_candidate_id"] != c.id
                || source["decision"] != review.action
                || source["created_at"].as_str().map(timestamp).transpose()?
                    != Some(review.created_at)
                || review.payload["metrix_source_sha256"]
                    .as_str()
                    .is_none_or(|s| !hash(s))
            {
                return Err(Error::Invalid);
            }
            if let Some(result) = source["memory_item_id"].as_str() {
                let lineage:Option<Uuid>=sqlx::query_scalar("SELECT lineage_id FROM memory_item_versions WHERE binding_id=$1 AND id=$2 AND payload IS NOT NULL")
                    .bind(scope.binding_id).bind(result).fetch_optional(&mut *a.tx).await?;
                if !lineage.is_some_and(|id| result_lineages.contains(&id)) {
                    return Err(Error::Invalid);
                }
            }
        }
        let digest = fingerprint(&group)?;
        let previous:Option<String>=sqlx::query_scalar("SELECT normalized_sha256 FROM memory_metrix_candidate_groups WHERE binding_id=$1 AND candidate_id=$2")
            .bind(scope.binding_id).bind(&c.id).fetch_optional(&mut *a.tx).await?;
        if let Some(previous) = previous {
            if previous != digest || fingerprint(&actual(&mut a, &c.id).await?)? != digest {
                return Err(Error::Conflict);
            }
        } else {
            if complete {
                return Err(Error::Conflict);
            }
            let actor = stable_id(
                "actor",
                owner,
                &format!(
                    "{}:{}",
                    r.created_by_actor_type,
                    r.created_by_actor_id.as_deref().unwrap_or("")
                ),
            );
            let inactive_credential = stable_id("inactive_candidate_credential", owner, &c.id);
            sqlx::query("INSERT INTO memory_write_candidates(id,tenant_id,binding_id,actor_id,credential_id,sensitivity,lineages,source_incarnations,target_id,target_revision,payload,status,result_id,owner_action_required,created_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,true,$14)")
                .bind(&c.id).bind(scope.tenant_id).bind(scope.binding_id).bind(actor).bind(inactive_credential)
                .bind(&r.sensitivity).bind(&lineages).bind(source_ids).bind(c.proposal.target.as_ref().map(|t|&t.id))
                .bind(c.proposal.target.as_ref().map(|t|t.revision)).bind(serde_json::to_value(c)?).bind(&c.status)
                .bind(&c.result_id).bind(timestamp(&r.created_at)?).execute(&mut *a.tx).await?;
            for review in &group.reviews {
                sqlx::query("INSERT INTO memory_write_reviews(id,candidate_id,actor_id,action,payload,created_at) VALUES($1,$2,$3,$4,$5,$6)")
                    .bind(review.id).bind(&c.id).bind(review.actor_id).bind(&review.action).bind(&review.payload)
                    .bind(review.created_at).execute(&mut *a.tx).await?;
            }
            // A candidate's evidence and its resulting item are a deletion
            // family even though the two projections were imported separately.
            // Do not reverse the result edge and manufacture a lineage cycle.
            for parent in r
                .lineage_parents
                .iter()
                .filter(|id| !result_lineages.contains(id))
            {
                sqlx::query("INSERT INTO memory_item_derivations(tenant_id,child,parent) VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
                    .bind(scope.tenant_id).bind(r.lineage_id).bind(parent).execute(&mut *a.tx).await?;
            }
            for result in &result_lineages {
                sqlx::query("INSERT INTO memory_item_derivations(tenant_id,child,parent) VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
                    .bind(scope.tenant_id).bind(result).bind(r.lineage_id).execute(&mut *a.tx).await?;
            }
            sqlx::query("INSERT INTO memory_metrix_candidate_groups(binding_id,candidate_id,lineage_id,reviews,sha256,normalized_sha256) VALUES($1,$2,$3,$4,$5,$6)")
                .bind(scope.binding_id).bind(&c.id).bind(r.lineage_id).bind(expected.reviews).bind(&expected.sha256).bind(digest)
                .execute(&mut *a.tx).await?;
            a.advance().await?;
        }
        a.commit().await
    }
    pub async fn finish_metrix_candidates(
        &self,
        scope: &Scope,
        fence: &Fence,
        plan: &Manifest,
    ) -> Result<()> {
        plan.validate(scope, fence)?;
        let mut a = self.migration_access(scope, fence, plan).await?;
        verify_complete(&mut a, plan).await?;
        sqlx::query(
            "UPDATE memory_metrix_candidate_imports SET completed=true WHERE binding_id=$1",
        )
        .bind(scope.binding_id)
        .execute(&mut *a.tx)
        .await?;
        a.commit().await
    }
}

pub(super) async fn verify_complete(a: &mut Access, plan: &Manifest) -> Result<()> {
    plan.validate(&a.scope, &a.fence)?;
    let scope = a.scope.clone();
    saved_plan(a, plan).await?;
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_write_candidates WHERE binding_id=$1")
            .bind(scope.binding_id)
            .fetch_one(&mut *a.tx)
            .await?;
    if count != plan.groups.len() as i64 {
        return Err(Error::Incomplete);
    }
    for group in &plan.groups {
        let saved:Option<(String,String,i64)>=sqlx::query_as("SELECT sha256,normalized_sha256,reviews FROM memory_metrix_candidate_groups WHERE binding_id=$1 AND candidate_id=$2")
                .bind(scope.binding_id).bind(&group.candidate_id).fetch_optional(&mut *a.tx).await?;
        let (sha, digest, reviews) = saved.ok_or(Error::Incomplete)?;
        if sha != group.sha256
            || reviews != group.reviews
            || fingerprint(&actual(a, &group.candidate_id).await?)? != digest
        {
            return Err(Error::Conflict);
        }
    }
    Ok(())
}
