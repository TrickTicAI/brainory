//! Bounded identities/scores for private in-place causal matching, no text.
use super::*;

const CAP: usize = 256;

#[cfg(test)]
tokio::task_local! { pub(crate) static TEST_CANDIDATES: bool; }

pub(in crate::memory::retrieval) fn enabled() -> bool {
    #[cfg(test)]
    {
        // Fixture-only default; production always requires the extra switch.
        TEST_CANDIDATES.try_with(|v| *v).unwrap_or(true)
    }
    #[cfg(not(test))]
    {
        std::env::var("TRICKTIC_RECALL_CAUSAL_CANDIDATES").as_deref() == Ok("1")
    }
}

pub(in crate::memory::retrieval) struct Trace {
    rows: Vec<(String, Value)>,
    total: usize,
    query_sha256: String,
}

impl Trace {
    pub(in crate::memory::retrieval) fn new(
        scope: &Scope,
        q: &Recall,
        scores: &[Ranked],
        lexical: &[(String, f32)],
        semantic: &[(String, f32)],
    ) -> Self {
        let rank = |leg: &[(String, f32)], id: &str| {
            leg.iter().position(|(item, _)| item == id).map(|i| i + 1)
        };
        Self {
            rows: scores
                .iter()
                .take(CAP)
                .enumerate()
                .map(|(i, s)| {
                    let identity = json!([
                        "memory.retrieval-candidate/v1",
                        scope.binding_id,
                        s.id,
                        s.revision
                    ]);
                    (
                        s.id.clone(),
                        json!({
                            "item_sha256":format!("{:x}", Sha256::digest(identity.to_string())),
                            "fusion_rank":i+1,"lexical_rank":rank(lexical,&s.id),
                            "semantic_rank":rank(semantic,&s.id),"lexical_score":s.lexical,
                            "semantic_score":s.semantic,"rerank_score":null,"relevance_score":null,
                            "relevance_and_supersession_passed":false,"automatic_passed":null,
                            "automatic_reason":null
                        }),
                    )
                })
                .collect(),
            total: scores.len(),
            query_sha256: format!("{:x}", Sha256::digest(q.query.as_bytes())),
        }
    }

    pub(in crate::memory::retrieval) fn relevance(
        &mut self,
        score: &Ranked,
        cutoff: f32,
        kind: &'static str,
    ) {
        if let Some((_, row)) = self.rows.iter_mut().find(|(id, _)| id == &score.id) {
            row["rerank_score"] = json!(score.rerank);
            row["relevance_score"] = json!(score.score);
            row["relevance_cutoff"] = json!(cutoff);
            row["relevance_no_safe_cutoff"] = json!(!cutoff.is_finite());
            row["score_kind"] = json!(kind);
        }
    }

    pub(in crate::memory::retrieval) fn automatic(
        &mut self,
        score: &Ranked,
        reason: Option<&'static str>,
    ) {
        if let Some((_, row)) = self.rows.iter_mut().find(|(id, _)| id == &score.id) {
            // The lexical-only selector may replace the preliminary relevance
            // score. Retain the score actually passed to automatic calibration.
            row["automatic_input_score"] = json!(score.score);
            row["relevance_and_supersession_passed"] = json!(true);
            row["automatic_passed"] = json!(reason.is_none());
            row["automatic_reason"] = json!(reason);
        }
    }

    /// Asked recall: whether the row passed relevance admission. Admission
    /// precedes the item budget; delivery is the receipt's selection.
    pub(in crate::memory::retrieval) fn deliberate(&mut self, score: &Ranked, passed: bool) {
        if let Some((_, row)) = self.rows.iter_mut().find(|(id, _)| id == &score.id) {
            row["rerank_score"] = json!(score.rerank);
            row["relevance_and_supersession_passed"] = json!(passed);
        }
    }

    pub(in crate::memory::retrieval) fn finish(self, space: &Value) -> Value {
        json!({"version":"memory.retrieval-candidates/v1","cap":CAP,
            "total":self.total,"truncated":self.total-self.rows.len(),
            "query_sha256":self.query_sha256,
            "score_space_sha256":format!("{:x}",Sha256::digest(space.to_string())),
            "population":"hydrated_authorized_candidates_fusion_order",
            "rows":self.rows.into_iter().map(|(_,row)| row).collect::<Vec<_>>()})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mem110_candidate_trace_bound_hash_and_rejection_controls() {
        // Identity construction is tested through the real engine fixture;
        // this exercises the independent hard output bound and stage records.
        let rows = (0..CAP)
            .map(|i| (format!("private-{i}"), json!({"item_sha256":"hashed"})))
            .collect();
        let mut trace = Trace {
            rows,
            total: CAP + 10,
            query_sha256: "hashed".into(),
        };
        let score = Ranked {
            id: "private-0".into(),
            revision: 1,
            candidate: false,
            lexical: 0.3,
            semantic: Some(0.6),
            rerank: Some(0.2),
            score: 0.2,
        };
        trace.relevance(&score, 0.8, "provider_rerank");
        trace.automatic(&score, Some("calibrated_relevance"));
        let result = trace.finish(&json!({"model":"private-model"}));
        assert_eq!(result["truncated"], 10);
        assert_eq!(result["rows"].as_array().unwrap().len(), CAP);
        assert_eq!(result["rows"][0]["automatic_passed"], false);
        assert_eq!(result["rows"][0]["automatic_input_score"], json!(0.2f32));
        assert!(!result.to_string().contains("private-"));
    }
}
