//! Candidate/review extraction from Metrix 2f02e08c. Policy stays independent
//! of model transport. This backend remains isolated behind OwnedFixture.
use crate::memory::{
    domain::*,
    store::items::{formatted, Access, Error, ItemStore, Result},
};
use memory_protocol::{
    memory::{ActorKind, Fence, Mode, Scope},
    Uuid,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::Row;
use time::OffsetDateTime;
mod admission;
mod backlog;
mod dispatch;
mod duplicates;
pub mod family;
mod host;
mod http;
pub mod policy;
mod receipts;
pub mod resolution;
mod review;
pub mod settle;
#[cfg(test)]
mod tests;
pub(in crate::memory) mod timing;
pub(in crate::memory) mod tools;
mod view;
mod words;
pub use host::{HostAttestation, HostPromotion};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    pub record: Record,
    pub sources: Vec<Source>,
    pub target: Option<Target>,
    pub admission_id: Option<Uuid>,
    #[serde(default)]
    pub forget: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub id: String,
    pub revision: i64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Candidate {
    pub id: String,
    pub revision: i64,
    pub status: String,
    pub proposal: Proposal,
    pub owner_required: bool,
    pub result_id: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Review {
    pub expected_revision: i64,
    pub action: String,
    pub merge_target: Option<Target>,
    /// Scope changes are approved as a new exact candidate revision/digest.
    pub applicability: Option<Applicability>,
    pub applicability_confirmation: Option<crate::memory::store::items::Confirmation>,
}
/// An owner-authenticated client relaying an agent's proposal (the Metrix
/// front door, or TrickTic's own client). It can only lower authority: the
/// record is agent-written and is promoted by the write-time gate or by the
/// judge, never as owner truth.
#[derive(Clone, Debug)]
pub(in crate::memory) struct AgentProposal {
    /// Metrix's write-time gate for server-attested standalone agent writes.
    pub auto_promote: bool,
    /// An authenticated host's attestation, for an agent grant writing to its
    /// project or global binding without a workspace admission (EX-10).
    pub host: Option<Source>,
}
pub const AGENT_WRITE_POLICY: &str = "metrix.memory.judge_gated_promotion.v1";
pub const AGENT_WRITE_JUDGE: &str = "memory.agent_write_judge";
#[derive(Debug, Serialize, Deserialize)]
pub struct CandidatePage {
    pub items: Vec<Candidate>,
    pub next_cursor: Option<String>,
    pub snapshot_revision: i64,
}

impl ItemStore {
    pub async fn create_candidate(
        &self,
        scope: &Scope,
        fence: &Fence,
        key: &str,
        proposal: Proposal,
    ) -> Result<Value> {
        self.create_candidate_input(scope, fence, key, proposal, None, None)
            .await
    }
    pub(in crate::memory::candidates) async fn create_candidate_input(
        &self,
        scope: &Scope,
        fence: &Fence,
        key: &str,
        mut proposal: Proposal,
        input: Option<Value>,
        agent: Option<AgentProposal>,
    ) -> Result<Value> {
        // An owner relaying an agent's proposal, or a host's agent grant.
        let relayed = agent
            .as_ref()
            .filter(|p| scope.actor_kind == ActorKind::Owner && p.host.is_none());
        let hosted = agent
            .as_ref()
            .filter(|p| scope.actor_kind == ActorKind::Agent && p.host.is_some());
        let proposed = relayed.or(hosted);
        if agent.is_some() && proposed.is_none() {
            return Err(Error::Invalid);
        }
        let capability = if scope.actor_kind == ActorKind::Owner {
            "memory.manage_content"
        } else if proposal.forget {
            "forget"
        } else if proposal.target.is_some() {
            "correct"
        } else {
            "remember"
        };
        let compared = (scope.actor_kind == ActorKind::Agent || relayed.is_some())
            && proposal.target.is_none()
            && !proposal.forget
            && proposal.record.kind == "semantic";
        // The slow part, done while the project is still free for others. Admission
        // changes only the sources, so this stays the answer for the same record.
        let before = if compared && self.context().enabled() {
            timing::mark(timing::Stage::Dedupe);
            self.search_before(scope, &proposal.record).await
        } else {
            None
        };
        timing::mark(timing::Stage::Admission);
        let mut a = self.access(scope, fence, capability, true).await?;
        if scope.actor_kind != ActorKind::Owner
            || scope.scope_type == "business_context"
            || proposed.is_some()
        {
            a.learning()?;
        }
        timing::mark(timing::Stage::Replay);
        let digest = a.request_mac(
            &input.unwrap_or_else(|| json!({"operation":"create_candidate","proposal":proposal})),
        )?;
        if let Some(result) = a.replay(key, &digest).await? {
            // A retry of a committed write: the original result, never a duplicate.
            timing::replayed();
            timing::mark(timing::Stage::Commit);
            a.commit().await?;
            return Ok(result);
        }
        if let Some(host) = hosted.and_then(|p| p.host.clone()) {
            a.admit_host(&mut proposal, host).await?;
        } else {
            a.admit(&mut proposal).await?;
        }
        if relayed.is_some() {
            for s in &mut proposal.sources {
                s.trust_tier = "derived_untrusted".into();
                s.source_authority = "agent".into();
            }
        }
        timing::mark(timing::Stage::Dedupe);
        if compared {
            proposal.target = a.duplicate_target_after(&proposal.record, before).await?;
        }
        timing::mark(timing::Stage::Insert);
        let target = if let Some(t) = &proposal.target {
            Some(a.current_target(t).await?)
        } else {
            None
        };
        if target.as_ref().is_some_and(|v| {
            v.record.sensitivity != proposal.record.sensitivity
                || v.record.scope_type != proposal.record.scope_type
                || v.record.scope_id != proposal.record.scope_id
        }) {
            return Err(Error::Conflict);
        }
        if proposal.forget && target.is_none() {
            return Err(Error::Invalid);
        }
        proposal.record.instruction_risk = if policy::risk(&proposal.record) {
            "high"
        } else {
            "none"
        }
        .into();
        let document_derived = proposal.sources.iter().any(policy::document_source);
        let owner_required = target.as_ref().is_some_and(|v| v.record.requires_owner())
            || proposal.record.instruction_risk == "high"
            || proposal.record.sensitivity == "sensitive"
            || document_derived;
        // Authority is assigned here, never supplied by proposal metadata.
        let owner = scope.actor_kind == ActorKind::Owner && relayed.is_none();
        proposal.record.trust_tier = if owner && !document_derived {
            "owner"
        } else {
            "derived_untrusted"
        }
        .into();
        proposal.record.source_authority = if document_derived {
            "external"
        } else if owner {
            "owner"
        } else {
            "agent"
        }
        .into();
        proposal.record.created_by_actor_type = if owner { "user" } else { "agent" }.into();
        proposal.record.created_by_actor_id = Some(scope.actor_id.to_string());
        proposal.record.verified_at = None;
        proposal.record.review_status = "pending".into();
        proposal.record.read_only = false;
        proposal.record.pinned = false;
        proposal.record.policy_epochs = fence.policy_epochs.clone();
        proposal.record.aliases.clear();
        proposal.record.extensions.clear();
        if let Some(metadata) = proposal.record.metadata.as_object_mut() {
            for field in [
                "correction_judge",
                "auto_promotion",
                "agent_write_promotion",
                "judge_verdict",
                "review_required",
                "agent_write",
                "automatic_decision",
            ] {
                metadata.remove(field);
            }
        }
        if let Some(p) = proposed {
            proposal
                .record
                .metadata
                .as_object_mut()
                .ok_or(Error::Invalid)?
                .insert(
                    "agent_write".into(),
                    json!({"policy":AGENT_WRITE_POLICY,"gate":if p.auto_promote {"write_time"} else {"judge"}}),
                );
        }
        proposal.record.validate()?;
        validate_owner_edit(&proposal.record)?;
        let mut source_check = proposal.record.clone();
        source_check.metadata = serde_json::to_value(&proposal.sources)?;
        validate_owner_edit(&source_check)?;
        if proposal.sources.is_empty() || proposal.sources.len() > 200 {
            return Err(Error::Invalid);
        }
        let id = format!("memcand_{}", Uuid::new_v4());
        proposal.record.id = format!("mem_{}", Uuid::new_v4());
        proposal.record.lineage_id = Uuid::new_v4();
        proposal.record.lineage_parents = target
            .as_ref()
            .map(|v| vec![v.record.lineage_id])
            .unwrap_or_default();
        proposal.record.predecessor_id = None;
        proposal.record.revision = 1;
        let mut lineages = proposal.record.lineage_parents.clone();
        lineages.push(proposal.record.lineage_id);
        let source_ids: Vec<_> = proposal.sources.iter().map(|s| s.incarnation_id).collect();
        a.check_write_fences(&lineages, &source_ids).await?;
        let mut c = Candidate {
            id: id.clone(),
            revision: 1,
            status: "pending".into(),
            proposal,
            owner_required,
            result_id: None,
        };
        let credential = a.credential().await?;
        sqlx::query("INSERT INTO memory_write_candidates(id,tenant_id,binding_id,actor_id,credential_id,admission_id,sensitivity,lineages,source_incarnations,target_id,target_revision,payload) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)")
            .bind(&id).bind(scope.tenant_id).bind(scope.binding_id).bind(scope.actor_id).bind(credential).bind(c.proposal.admission_id).bind(&c.proposal.record.sensitivity).bind(lineages).bind(source_ids).bind(c.proposal.target.as_ref().map(|t|&t.id)).bind(c.proposal.target.as_ref().map(|t|t.revision)).bind(serde_json::to_value(&c)?).execute(&mut *a.tx).await?;
        let mut automatic = if let Some(p) = proposed {
            !c.owner_required
                && (c.proposal.forget
                    || (p.auto_promote
                        && c.proposal.target.is_none()
                        && !policy::narration(&c.proposal.record)))
        } else if scope.actor_kind == ActorKind::Agent && !c.owner_required {
            if c.proposal.forget {
                true
            } else if c.proposal.target.is_none() && !policy::narration(&c.proposal.record) {
                sqlx::query_scalar("SELECT auto_promote FROM memory_write_admissions WHERE id=$1")
                    .bind(c.proposal.admission_id)
                    .fetch_one(&mut *a.tx)
                    .await?
            } else {
                false
            }
        } else {
            false
        };
        if automatic {
            timing::checkpoint(timing::Stage::Promotion).await;
            let no_duplicate = compared && c.proposal.target.is_none();
            let result = a.promote_checked(&c, None, no_duplicate).await?;
            automatic = result["status"] == "promoted";
            c = a.candidate(&c.id).await?;
        }
        timing::mark(timing::Stage::JudgeQueue);
        // EX-14: an agent proposal never waits for the owner. What the
        // write-time gate did not promote goes to the judge (a correction to
        // the correction judge); what no judge can decide is rejected with its
        // reason, restorable from the review screen.
        if !automatic
            && (proposed.is_some() || scope.actor_kind == ActorKind::Agent)
            && matches!(scope.scope_type.as_str(), "project" | "global_user")
            && matches!(c.status.as_str(), "pending" | "deferred")
        {
            if let Some(reason) = settle::unjudgeable(&c) {
                a.finish_candidate(&c, "rejected", None, settle::rejection(reason))
                    .await?;
                c = a.candidate(&c.id).await?;
            } else {
                a.queue_agent_write_judge(&c).await?;
            }
        }
        timing::mark(timing::Stage::Receipt);
        a.advance().await?;
        let result = a
            .save_receipt(
                key,
                &digest,
                vec![id],
                json!({"candidate":c,"interface":"metrix.memory.mcp.v1","review_required":!automatic}),
            )
            .await?;
        timing::mark(timing::Stage::Commit);
        a.commit().await?;
        Ok(result)
    }
    pub async fn candidate_detail(
        &self,
        scope: &Scope,
        fence: &Fence,
        id: &str,
    ) -> Result<Candidate> {
        let mut a = self.access(scope, fence, "memory.inspect", false).await?;
        let c = a.candidate(id).await?;
        a.commit().await?;
        Ok(c)
    }
    pub async fn candidates(
        &self,
        scope: &Scope,
        fence: &Fence,
        snapshot: Option<i64>,
        after: Option<&str>,
        status: Option<&str>,
        limit: i64,
    ) -> Result<CandidatePage> {
        if !(1..=200).contains(&limit) {
            return Err(Error::Invalid);
        }
        let mut a = self.access(scope, fence, "memory.inspect", false).await?;
        if after.is_some() && snapshot != Some(a.snapshot) {
            return Err(Error::Expired);
        }
        // Filter before the page limit, so a status page is never cut short.
        let ids:Vec<String>=sqlx::query_scalar("SELECT id FROM memory_write_candidates WHERE binding_id=$1 AND payload IS NOT NULL AND sensitivity=ANY($2) AND ($3::text IS NULL OR id>$3) AND ($5::text IS NULL OR status=$5) ORDER BY id LIMIT $4")
            .bind(scope.binding_id).bind(&scope.sensitivities).bind(after).bind(limit+1).bind(status).fetch_all(&mut *a.tx).await?;
        let more = ids.len() > limit as usize;
        let mut items = vec![];
        for id in ids.into_iter().take(limit as usize) {
            items.push(a.candidate(&id).await?);
        }
        let next_cursor = if more {
            items.last().map(|c| c.id.clone())
        } else {
            None
        };
        let snapshot_revision = a.snapshot;
        a.commit().await?;
        Ok(CandidatePage {
            items,
            next_cursor,
            snapshot_revision,
        })
    }
}
impl Access {
    pub(in crate::memory) async fn candidate(&mut self, id: &str) -> Result<Candidate> {
        let row=sqlx::query("SELECT revision,status,result_id,payload,owner_action_required FROM memory_write_candidates WHERE id=$1 AND binding_id=$2 AND sensitivity=ANY($3) AND payload IS NOT NULL")
            .bind(id).bind(self.scope.binding_id).bind(&self.scope.sensitivities).fetch_optional(&mut *self.tx).await?.ok_or(Error::NotFound)?;
        let mut c: Candidate = serde_json::from_value(row.try_get("payload")?)?;
        c.revision = row.try_get("revision")?;
        c.status = row.try_get("status")?;
        c.result_id = row.try_get("result_id")?;
        c.owner_required |= row.try_get::<bool, _>("owner_action_required")?;
        self.authorize_record(&c.proposal.record)?;
        if let Applicability::BusinessContext { scope } = &c.proposal.record.applicability {
            self.business_source(scope).await?;
        }
        if let Some(id) = &c.result_id {
            self.stored(id).await?;
        }
        Ok(c)
    }
    pub(in crate::memory) async fn current_target(&mut self, t: &Target) -> Result<Version> {
        let row = self.stored(&t.id).await?;
        if row.revision != t.revision || row.recorded_until.is_some() {
            return Err(Error::Conflict);
        }
        let v = self.hydrate(row).await?;
        if v.record.status != "active" || matches!(v.record.kind.as_str(), "pointer" | "procedural")
        {
            return Err(Error::Conflict);
        }
        Ok(v)
    }
    /// Queue the judge for an agent proposal under the Scope and Fence
    /// that admitted it. The worker submits it once a model is configured; work
    /// that expires or is refused (a changed grant or policy) is rejected with
    /// its reason, never left for the owner.
    pub(in crate::memory) async fn queue_agent_write_judge(&mut self, c: &Candidate) -> Result<()> {
        // A short delay lets a client that promotes right after writing win.
        crate::memory::jobs::processing::consolidation::judge::queue(
            &mut self.tx,
            &self.scope,
            &self.fence,
            c,
            60,
        )
        .await
        .map_err(|e| match e {
            crate::memory::jobs::Error::Invalid => Error::Invalid,
            crate::memory::jobs::Error::Conflict => Error::Conflict,
            crate::memory::jobs::Error::NotFound => Error::NotFound,
            crate::memory::jobs::Error::Denied => Error::Denied,
            _ => Error::Unavailable,
        })?;
        Ok(())
    }
    pub(in crate::memory) async fn credential(&mut self) -> Result<Uuid> {
        Ok(sqlx::query_scalar(
            "SELECT credential_id FROM memory_facade_grants WHERE binding_id=$1 AND actor_id=$2",
        )
        .bind(self.scope.binding_id)
        .bind(self.scope.actor_id)
        .fetch_one(&mut *self.tx)
        .await?)
    }
    pub(in crate::memory) async fn check_write_fences(
        &mut self,
        lineages: &[Uuid],
        sources: &[Uuid],
    ) -> Result<()> {
        let blocked:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1 AND (lineage_id=ANY($2) OR source_incarnation=ANY($3)))")
            .bind(self.scope.tenant_id).bind(lineages).bind(sources).fetch_one(&mut *self.tx).await?;
        if blocked {
            Err(Error::NotFound)
        } else {
            Ok(())
        }
    }
}
