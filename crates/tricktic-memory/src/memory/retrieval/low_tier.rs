//! Preserve Metrix's explicit, low-risk pending/deferred candidate tier.
use super::*;
use crate::memory::candidates::Candidate;
impl Retrieval {
    pub(super) async fn low_tier(&self, a: &mut Access, q: &Recall) -> Result<Vec<Ranked>> {
        if q.as_of.is_some() {
            return Ok(vec![]);
        }
        let ids:Vec<String>=sqlx::query_scalar("SELECT id FROM memory_write_candidates WHERE binding_id=$1 AND payload IS NOT NULL AND sensitivity=ANY($2) AND sensitivity IN ('normal','internal') AND status IN ('pending','deferred') AND payload->>'owner_required'='false' AND payload#>>'{proposal,record,trust_tier}'='derived_untrusted' AND payload#>>'{proposal,record,instruction_risk}'='none' AND payload#>>'{proposal,record,kind}' IN ('semantic','episodic','note') AND (cardinality($3::text[])=0 OR sensitivity=ANY($3)) AND ($4::text IS NULL OR payload#>>'{proposal,record,entity_id}'=$4) AND (payload#>>'{proposal,record,applicability,kind}' IN ('project','owner_preference') OR (payload#>>'{proposal,record,applicability,kind}'='business_context' AND EXISTS(SELECT 1 FROM memory_capture_sources bs WHERE bs.binding_id=memory_write_candidates.binding_id AND bs.source_kind='business' AND bs.business_applicability=memory_write_candidates.payload#>'{proposal,record,applicability,scope}' AND NOT bs.erased AND NOT bs.excluded AND NOT bs.internal)) OR (payload#>>'{proposal,record,applicability,kind}'='workspace' AND ($5 OR (payload#>>'{proposal,record,applicability,observation,workspace_id}'=$6 AND payload#>>'{proposal,record,applicability,observation,id}'=$7)))) AND to_tsvector('simple',concat_ws(' ',payload#>>'{proposal,record,title}',payload#>>'{proposal,record,summary}',payload#>>'{proposal,record,content}')) @@ plainto_tsquery('simple',$8) ORDER BY id LIMIT 100")
            .bind(a.scope.binding_id).bind(&a.scope.sensitivities).bind(&q.allowed_sensitivities).bind(&q.entity_id).bind(q.include_historical_workspaces).bind(q.workspace_id.map(|v|v.to_string())).bind(q.observation_id.map(|v|v.to_string())).bind(&q.query).fetch_all(&mut *a.tx).await?;
        let mut ranked = Vec::new();
        let cutoff = q
            .relevance_threshold
            .or(q.budget.relevance_threshold)
            .unwrap_or(rank::DEFAULT_MEMORY_RELEVANCE_THRESHOLD);
        for id in ids {
            let c = a.candidate(&id).await?;
            if !eligible(&c, q, &a.scope) || !admitted(a, &c).await? {
                continue;
            }
            let r = &c.proposal.record;
            let lexical =
                rank::memory_text_relevance_score(&q.query, &r.title, &r.summary, &r.content);
            let score = rank::normalize_memory_text_relevance_score(lexical) * 0.8;
            if score >= cutoff {
                ranked.push(Ranked {
                    id: c.id,
                    revision: c.revision,
                    candidate: true,
                    lexical,
                    semantic: None,
                    rerank: None,
                    score,
                });
            }
        }
        ranked.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.id.cmp(&b.id)));
        Ok(ranked)
    }
}
pub(super) fn eligible(c: &Candidate, q: &Recall, scope: &Scope) -> bool {
    let r = &c.proposal.record;
    ["pending", "deferred"].contains(&c.status.as_str())
        && !c.owner_required
        && r.trust_tier == "derived_untrusted"
        && r.instruction_risk == "none"
        && ["normal", "internal"].contains(&r.sensitivity.as_str())
        && domain::policy::applicable(r, &selection(q, scope))
        && identifiers::match_record(&q.query, r) != identifiers::MemoryIdentifierMatch::Conflict
        && !crate::memory::candidates::policy::risk(r)
        && !crate::memory::candidates::policy::narration(r)
}

pub(super) async fn admitted(a: &mut Access, c: &Candidate) -> Result<bool> {
    if let Some(id) = c.proposal.admission_id {
        Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_write_admissions WHERE id=$1 AND binding_id=$2 AND NOT excluded AND revoked_at IS NULL)").bind(id).bind(a.scope.binding_id).fetch_one(&mut *a.tx).await?)
    } else {
        Ok(false)
    }
}
