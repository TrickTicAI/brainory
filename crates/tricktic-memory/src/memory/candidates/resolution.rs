//! EXUSE-45: one independent second opinion. Since EX-14 a disagreement is
//! rejected with both votes recorded, never left for the owner.
use super::*;
use crate::memory::{
    jobs::{
        self,
        registry::{self, Failure, Step},
        Context,
    },
    ports::{Model, Sources},
};
use memory_protocol::memory::{
    jobs::{Reference, SourceRef},
    providers::generation::{Mode as GenerationMode, Request},
};
use sqlx::{Postgres, Transaction};
use std::sync::Arc;
#[derive(Clone)]
pub struct Resolution {
    store: ItemStore,
    primary: Arc<dyn Model>,
    audit: Arc<dyn Model>,
}
impl Resolution {
    pub fn new(
        store: ItemStore,
        primary: Arc<dyn Model>,
        audit: Arc<dyn Model>,
    ) -> jobs::Result<Self> {
        Ok(Self {
            store,
            primary,
            audit,
        })
    }
    pub fn register(&self, registry: &mut registry::Registry) -> jobs::Result<()> {
        registry.source("candidates", Arc::new(CandidateSources))?;
        registry.register(
            registry::Descriptor {
                kind: "memory.candidate_judge",
                capability: "remember",
                purpose: registry::PurposeClass::Learning,
            },
            Arc::new(self.clone()),
        )
    }
}
pub struct CandidateSources;
#[async_trait::async_trait]
impl Sources for CandidateSources {
    async fn validate(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        r: &Reference,
        source: &SourceRef,
    ) -> jobs::Result<()> {
        let c = load(tx, r, &source.id, source.revision).await?;
        if c.proposal.record.lineage_id != source.lineage
            || !c
                .proposal
                .sources
                .iter()
                .any(|s| s.incarnation_id == source.incarnation)
        {
            return Err(jobs::Error::Denied);
        }
        Ok(())
    }
}
async fn load(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    id: &str,
    revision: i64,
) -> jobs::Result<Candidate> {
    let row=sqlx::query("SELECT c.payload,c.revision,c.status FROM memory_write_candidates c WHERE c.binding_id=$1 AND c.tenant_id=$2 AND c.id=$3 AND c.revision=$4 AND c.payload IS NOT NULL AND c.status IN ('pending','deferred') AND NOT c.owner_action_required AND c.sensitivity=ANY($5) AND c.created_at<=clock_timestamp()-interval '24 hours' AND (c.admission_id IS NULL OR EXISTS(SELECT 1 FROM memory_write_admissions a WHERE a.id=c.admission_id AND NOT a.excluded AND a.revoked_at IS NULL AND a.expires_at>clock_timestamp() AND a.fence=$6)) AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=c.tenant_id AND (f.lineage_id=ANY(c.lineages) OR f.source_incarnation=ANY(c.source_incarnations))) FOR SHARE OF c")
        .bind(r.scope.binding_id).bind(r.scope.tenant_id).bind(id).bind(revision).bind(&r.scope.sensitivities).bind(json!(r.fence)).fetch_optional(&mut **tx).await?.ok_or(jobs::Error::Denied)?;
    let mut c: Candidate = serde_json::from_value(row.try_get("payload")?)?;
    c.revision = row.try_get("revision")?;
    c.status = row.try_get("status")?;
    let record = &c.proposal.record;
    if !crate::memory::domain::policy::applicable(
        record,
        &crate::memory::domain::policy::Selection {
            business_context_id: crate::memory::domain::policy::business_context(&r.scope),
            workspace_id: r.workspace_id,
            observation_id: r.observation_id,
            include_historical_workspaces: false,
        },
    ) || record.metadata["independent_quality"]["verdict"] != "unsure"
    {
        return Err(jobs::Error::Denied);
    }
    Ok(c)
}
fn evidence(c: &Candidate) -> Value {
    // Both models see identical evidence. The new primary vote is never sent
    // to the audit model, preventing agreement by anchoring.
    json!({"candidates":[{"id":c.id,"title":c.proposal.record.title,"content":c.proposal.record.content,"sources":c.proposal.sources}],"counterexamples":crate::memory::quality::criteria::memory_audit_negative_examples(),"rejection_rules":crate::memory::quality::criteria::MEMORY_AUDIT_REJECTION_RULES})
}
pub fn second_opinion_decision(
    primary: f64,
    audit: f64,
    approved: bool,
    judged: bool,
) -> &'static str {
    if !judged || !primary.is_finite() || !audit.is_finite() {
        "owner_required"
    } else if primary >= 0.70 && approved && audit >= 0.70 {
        "approve"
    } else if primary < 0.30 && !approved {
        "reject"
    } else {
        "owner_required"
    }
}
#[async_trait::async_trait]
impl registry::Handler for Resolution {
    async fn execute(&self, ctx: &Context, _payload: &Value) -> std::result::Result<Step, Failure> {
        let r = ctx.reference();
        let [source] = r.sources.as_slice() else {
            return Err(Failure::Permanent);
        };
        if source.family != "candidates" || ctx.checkpoint() > 1 {
            return Err(Failure::Permanent);
        }
        let mut a = self
            .store
            .access(&r.scope, &r.fence, "remember", false)
            .await
            .map_err(|_| Failure::Permanent)?;
        let c = load(&mut a.tx, r, &source.id, source.revision)
            .await
            .map_err(|_| Failure::Permanent)?;
        a.commit().await.map_err(|_| Failure::Permanent)?;
        let mode = if ctx.checkpoint() == 0 {
            GenerationMode::Quality
        } else {
            GenerationMode::PromotionAudit
        };
        let request = json!(Request::new(mode, evidence(&c)));
        let model = if ctx.checkpoint() == 0 {
            &self.primary
        } else {
            &self.audit
        };
        let reply = ctx
            .model(model.as_ref(), mode.surface().key(), &request)
            .await?;
        if reply["origin"] != "model" || reply["judged"] != true {
            return Err(Failure::InvalidOutput);
        }
        crate::memory::providers::generation::response(
            &request,
            &json!({"output":reply["output"]}),
        )
        .map_err(|_| Failure::InvalidOutput)?;
        crate::memory::providers::generation::validate_identity(&reply["model"])
            .map_err(|_| Failure::InvalidOutput)?;
        Ok(Step {
            done: ctx.checkpoint() == 1,
            result: json!({"job":ctx.job_id(),"step":ctx.checkpoint(),"candidate":c,"output":reply["output"],"model":reply["model"]}),
        })
    }
    async fn commit(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        r: &Reference,
        result: &Value,
    ) -> jobs::Result<()> {
        let saved: Candidate = serde_json::from_value(result["candidate"].clone())?;
        let c = load(tx, r, &saved.id, saved.revision).await?;
        if json!(c) != json!(saved) {
            return Err(jobs::Error::Conflict);
        }
        let job: Uuid = serde_json::from_value(result["job"].clone())?;
        crate::memory::providers::generation::validate_identity(&result["model"])
            .map_err(|_| jobs::Error::Invalid)?;
        let vote = &result["output"]["results"][0];
        if result["step"] == 0 {
            sqlx::query("INSERT INTO memory_candidate_judgments(job_id,binding_id,candidate_id,candidate_revision,primary_identity,audit_identity,primary_vote) VALUES($1,$2,$3,$4,$5,$6,$7)")
                .bind(job).bind(r.scope.binding_id).bind(&c.id).bind(c.revision).bind(&result["model"]).bind(json!({})).bind(vote).execute(&mut **tx).await?;
        } else {
            let (primary, identity):(Value,Value)=sqlx::query_as("SELECT primary_vote,primary_identity FROM memory_candidate_judgments WHERE job_id=$1 AND candidate_id=$2 AND candidate_revision=$3 AND primary_vote IS NOT NULL").bind(job).bind(&c.id).bind(c.revision).fetch_one(&mut **tx).await?;
            crate::memory::quality::audit::independent(&identity, &result["model"])?;
            let mut decision = second_opinion_decision(
                primary["score"].as_f64().ok_or(jobs::Error::Invalid)?,
                vote["score"].as_f64().ok_or(jobs::Error::Invalid)?,
                vote["approved"] == true,
                true,
            );
            if c.owner_required
                || c.proposal.target.is_some()
                || policy::risk(&c.proposal.record)
                || !matches!(c.proposal.record.kind.as_str(), "semantic" | "note")
                || c.proposal.record.requires_owner()
            {
                decision = "owner_required";
            }
            // Final commit rechecks duplicates while the binding policy lock is
            // held. A later item cannot turn a second opinion into a duplicate.
            let neighbours:Vec<Value>=sqlx::query_scalar("SELECT payload FROM memory_item_versions WHERE binding_id=$1 AND is_latest AND status='active' AND payload IS NOT NULL AND sensitivity=$2 AND payload->'applicability'=$3")
                .bind(r.scope.binding_id).bind(&c.proposal.record.sensitivity).bind(json!(c.proposal.record.applicability)).fetch_all(&mut **tx).await?;
            if decision == "approve"
                && neighbours.iter().any(|v| {
                    serde_json::from_value::<crate::memory::domain::Record>(v.clone()).is_ok_and(
                        |item| {
                            crate::memory::jobs::processing::consolidation::formation::related(
                                &c.proposal.record,
                                &item,
                            )
                        },
                    )
                })
            {
                decision = "owner_required";
            }
            sqlx::query(
                "UPDATE memory_candidate_judgments SET audit_vote=$2,decision=$3,audit_identity=$4 WHERE job_id=$1",
            )
            .bind(job)
            .bind(vote)
            .bind(decision)
            .bind(&result["model"])
            .execute(&mut **tx)
            .await?;
            let reference_evidence = json!({"policy":"metrix.memory.candidate_resolution.v1","primary":primary,"audit":vote,"decision":decision,"terminal":true});
            match decision {
                "approve" => {
                    crate::memory::jobs::processing::consolidation::write::publish_as(
                        tx, r, &c, None, true,
                    )
                    .await?
                }
                "reject" => {
                    crate::memory::jobs::processing::consolidation::write::finish(
                        tx,
                        r,
                        &c,
                        "rejected",
                        None,
                        reference_evidence,
                    )
                    .await?
                }
                // EX-14: a disagreement no longer waits for the owner. It is
                // rejected with both votes recorded, restorable by the owner.
                _ => {
                    let mut evidence = reference_evidence;
                    evidence["automatic_decision"] = json!(super::settle::POLICY);
                    evidence["reason"] = json!("second_opinion_not_confident");
                    crate::memory::jobs::processing::consolidation::write::finish(
                        tx, r, &c, "rejected", None, evidence,
                    )
                    .await?
                }
            }
            sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1").bind(r.scope.binding_id).execute(&mut **tx).await?;
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn independent_agreement_resolves_once_and_disagreement_needs_owner() {
        assert_eq!(second_opinion_decision(0.8, 0.8, true, true), "approve");
        assert_eq!(second_opinion_decision(0.2, 0.1, false, true), "reject");
        assert_eq!(
            second_opinion_decision(0.8, 0.3, false, true),
            "owner_required"
        );
        assert_eq!(
            second_opinion_decision(0.8, 0.8, true, false),
            "owner_required"
        );
    }
}
