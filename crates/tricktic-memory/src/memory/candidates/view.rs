//! Source-compatible candidate detail projection, with additive revision fields.
use super::*;
pub(super) fn candidate_wire(c: &Candidate, scope: &Scope) -> Result<Value> {
    let r = &c.proposal.record;
    let mut v = serde_json::to_value(r)?;
    v["id"] = json!(c.id);
    v["owner_id"] = json!(scope.upstream_owner_id);
    v["revision"] = json!(c.revision);
    v["status"] = json!(c.status);
    v["scope"] = json!({"type":r.scope_type,"id":r.scope_id});
    v["proposed_by_actor_type"] = json!(r.created_by_actor_type);
    v["proposed_by_actor_id"] = json!(r.created_by_actor_id);
    v["source_summary"] = json!("");
    v["updated_at"] = json!(r.created_at);
    for field in [
        "reviewed_at",
        "review_reason",
        "judge_verdict",
        "judge_rationale",
        "judge_policy",
        "judged_at",
    ] {
        v[field] = Value::Null;
    }
    v["owner_escalation_class"] = if c.owner_required {
        json!("owner_required")
    } else {
        Value::Null
    };
    if let Some(original) = r.extensions.get("metrix_candidate") {
        for field in [
            "source_summary",
            "updated_at",
            "reviewed_at",
            "review_reason",
            "judge_verdict",
            "judge_rationale",
            "judge_policy",
            "judged_at",
            "archived_at",
            "first_judged_at",
            "judge_attempts",
            "judge_error_class",
            "judge_retry_after",
            "owner_required_at",
        ] {
            v[field] = original[field].clone();
        }
    }
    Ok(v)
}
impl ItemStore {
    pub async fn candidate_view(&self, scope: &Scope, fence: &Fence, id: &str) -> Result<Value> {
        let mut a = self.access(scope, fence, "memory.inspect", false).await?;
        let c = a.candidate(id).await?;
        let reviews:Vec<Value>=sqlx::query_scalar("SELECT CASE WHEN payload ? 'metrix_review' THEN ((payload->'metrix_review')-'metadata_json') || jsonb_build_object('metadata',payload#>'{metrix_review,metadata_json}') ELSE jsonb_build_object('id',id,'memory_candidate_id',candidate_id,'reviewer_actor_id',coalesce(payload->>'owner_reviewer',actor_id::text),'reviewer_actor_type',CASE WHEN payload->>'owner_reviewer' IS NOT NULL OR payload->>'executor_kind'='owner' THEN 'user' ELSE 'memory_candidate_judge' END,'memory_item_id',NULL,'notes',NULL,'decision',action,'metadata',payload,'created_at',created_at) END FROM memory_write_reviews WHERE candidate_id=$1 ORDER BY created_at,id LIMIT 201").bind(id).fetch_all(&mut *a.tx).await?;
        if reviews.len() > 200 {
            return Err(Error::Incomplete);
        }
        let sources:Vec<_>=c.proposal.sources.iter().map(|s|json!({"id":s.id,"memory_candidate_id":c.id,"memory_item_id":null,"type":s.source_type,"source_id":s.source_id,"trust_tier":s.trust_tier,"source_authority":s.source_authority,"excerpt_ref":s.excerpt_ref,"evidence_note":s.evidence_note,"metadata":s.metadata,"created_at":s.created_at})).collect();
        let body = json!({"candidate":candidate_wire(&c,scope)?,"sources":sources,"reviews":reviews,"snapshot_revision":a.snapshot});
        a.commit().await?;
        Ok(body)
    }
}
