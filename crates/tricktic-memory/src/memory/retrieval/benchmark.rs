//! Provider-free accepted-item lexical setting, sharing the production selector.
use super::*;
impl Retrieval {
    pub(in crate::memory) async fn benchmark_ids(
        &self,
        a: &mut Access,
        q: &Recall,
        hook: bool,
        at: OffsetDateTime,
        strict: bool,
        automatic_policy: bool,
    ) -> Result<Vec<String>> {
        super::engine::validate(&a.scope, q)?;
        // This assertion also protects future helpers from quietly introducing
        // cache, receipt, learning or provider writes into benchmark replay.
        let read_only: String = sqlx::query_scalar("SHOW transaction_read_only")
            .fetch_one(&mut *a.tx)
            .await?;
        if read_only != "on" {
            return Err(Error::Conflict);
        }
        let at = q.as_of.as_deref().map(timestamp).transpose()?.unwrap_or(at);
        let records = self.candidates(a, q, None).await?;
        let candidates = records
            .iter()
            .map(|(r, _)| lexical::Candidate {
                id: &r.id,
                revision: r.revision,
                title: &r.title,
                summary: &r.summary,
                content: &r.content,
                fts_rank: r
                    .extensions
                    .get("fts_rank")
                    .and_then(Value::as_f64)
                    .map(|v| v as f32),
                authoritative_feedback: (r.extensions.get("authoritative_feedback")
                    == Some(&json!(true)))
                .then(|| {
                    r.extensions
                        .get("usefulness_score")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0)
                }),
                policy_multiplier: rank::policy_multiplier(r, at),
            })
            .collect::<Vec<_>>();
        Ok(lexical::select(&q.query, &candidates, hook)
            .into_iter()
            .filter(|s| !strict || s.score >= 0.9)
            .filter(|s| {
                !automatic_policy
                    || records
                        .iter()
                        .find(|(r, _)| r.id == s.id)
                        .is_some_and(|(r, _)| {
                            automatic::cold_matches(
                                &q.query,
                                &format!("{} {} {}", r.title, r.summary, r.content),
                            ) && automatic::accepts(
                                r,
                                q,
                                &a.scope,
                                (automatic::cutoff(false), automatic::cutoff(true)),
                            ) && !automatic::duplicate(r, &q.instruction_fingerprints)
                        })
            })
            .take(3)
            .map(|s| s.id.to_owned())
            .collect())
    }
}
