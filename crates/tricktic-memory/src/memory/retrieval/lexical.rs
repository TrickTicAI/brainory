//! Shared lexical fallback selection, also used by aggregate-only read-only
//! evidence replay. Callers must first admit corpus visibility and source fences.
use super::{identifiers, rank};
use identifiers::MemoryIdentifierMatch;

pub struct Candidate<'a> {
    pub id: &'a str,
    pub revision: i64,
    pub title: &'a str,
    pub summary: &'a str,
    pub content: &'a str,
    /// PostgreSQL simple-dictionary ts_rank_cd; None means no lexical match.
    pub fts_rank: Option<f32>,
    pub authoritative_feedback: Option<f64>,
    /// Strength-adjusted recency/usefulness, from admitted current evidence.
    pub policy_multiplier: f32,
}
pub struct Selected<'a> {
    pub id: &'a str,
    pub revision: i64,
    pub score: f32,
    pub relation: MemoryIdentifierMatch,
}
pub fn select<'a>(query: &str, candidates: &[Candidate<'a>], hook: bool) -> Vec<Selected<'a>> {
    let query_ids = identifiers::extract_memory_query_identifiers(query);
    let mut eligible = candidates
        .iter()
        .map(|c| {
            let ids = identifiers::extract_memory_identifiers(&format!(
                "{}\n{}\n{}",
                c.title, c.summary, c.content
            ));
            (c, identifiers::memory_identifier_match(&query_ids, &ids))
        })
        .filter(|(_, relation)| *relation != MemoryIdentifierMatch::Conflict)
        .collect::<Vec<_>>();
    // Identical pre-cap policy to candidates.sql. Exact identifiers have their
    // own bounded leg, so lexical popularity cannot consume all their slots.
    eligible.sort_by(|(a, ar), (b, br)| {
        br.cmp(ar)
            .then_with(|| {
                b.fts_rank
                    .unwrap_or(-1.0)
                    .total_cmp(&a.fts_rank.unwrap_or(-1.0))
            })
            .then(a.id.cmp(b.id))
    });
    let lexical = eligible
        .iter()
        .filter(|(c, _)| c.fts_rank.is_some())
        .take(100)
        .map(|(c, _)| c.id)
        .collect::<std::collections::HashSet<_>>();
    let mut exact = eligible
        .iter()
        .filter(|(_, r)| *r == MemoryIdentifierMatch::Exact)
        .map(|(c, _)| c.id)
        .collect::<Vec<_>>();
    exact.sort();
    exact.truncate(100);
    // The calibrated score is capped at one for abstention. Keep the original
    // lexical order when scores saturate, as Metrix's stable feedback sort does;
    // an arbitrary item ID must not decide which strongly matching fact wins.
    let mut lexical_order = eligible
        .iter()
        .map(|(c, _)| {
            (
                c.id,
                rank::memory_text_relevance_score(query, c.title, c.summary, c.content),
                c.policy_multiplier,
            )
        })
        .collect::<Vec<_>>();
    lexical_order.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(b.0)));
    // The fallback must retain the same temporal multiplier as the lexical RRF
    // leg; saturated abstention scores do not erase decay/usefulness ordering.
    let lexical_order = lexical_order
        .into_iter()
        .enumerate()
        .map(|(i, (id, _, multiplier))| (id, multiplier / (61.0 + i as f32)))
        .collect::<std::collections::HashMap<_, _>>();
    let mut selected = eligible
        .into_iter()
        .filter(|(c, _)| lexical.contains(c.id) || exact.binary_search(&c.id).is_ok())
        .filter_map(|(c, relation)| {
            if relation != MemoryIdentifierMatch::Exact
                && !super::query::anchored(
                    query,
                    &format!("{} {} {}", c.title, c.summary, c.content),
                )
            {
                return None;
            }
            let mut score = if relation == MemoryIdentifierMatch::Exact {
                1.0
            } else {
                rank::normalize_memory_text_relevance_score(rank::memory_text_relevance_score(
                    query, c.title, c.summary, c.content,
                ))
            };
            if let Some(feedback) = c.authoritative_feedback {
                score =
                    crate::memory::feedback::policy::memory_judged_relevance_score(score, feedback);
            }
            (score >= rank::DEGRADED_LEXICAL_RELEVANCE_THRESHOLD).then_some(Selected {
                id: c.id,
                revision: c.revision,
                score,
                relation,
            })
        })
        .collect::<Vec<_>>();
    selected.sort_by(|a, b| {
        b.relation
            .cmp(&a.relation)
            .then_with(|| b.score.total_cmp(&a.score))
            .then_with(|| lexical_order[b.id].total_cmp(&lexical_order[a.id]))
            .then(a.id.cmp(b.id))
    });
    if hook {
        if let Some(top) = selected.first().map(|s| s.score) {
            selected.retain(|s| {
                crate::memory::feedback::policy::memory_hook_margin_allows(
                    top,
                    s.score,
                    crate::memory::feedback::policy::DEFAULT_MEMORY_HOOK_SCORE_MARGIN,
                )
            });
        }
    }
    selected
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn saturated_scores_retain_lexical_evidence_before_arbitrary_ids() {
        let candidates = [
            Candidate {
                id: "a",
                revision: 1,
                title: "cache invalidation scope",
                summary: "",
                content: "",
                fts_rank: Some(1.0),
                authoritative_feedback: None,
                policy_multiplier: 1.0,
            },
            Candidate {
                id: "z",
                revision: 1,
                title: "cache invalidation scope boundary erasure",
                summary: "",
                content: "",
                fts_rank: Some(1.0),
                authoritative_feedback: None,
                policy_multiplier: 1.0,
            },
        ];
        let selected = select(
            "cache invalidation scope boundary erasure",
            &candidates,
            false,
        );
        assert_eq!(selected[0].score, 1.0);
        assert_eq!(selected[1].score, 1.0);
        assert_eq!(selected[0].id, "z");
        let mut candidates = candidates;
        candidates[0].policy_multiplier = rank::temporal_multiplier("semantic", 0.0, 1.0, 0.0);
        candidates[1].policy_multiplier = rank::temporal_multiplier("semantic", 720.0, 1.0, 0.0);
        assert_eq!(
            select(
                "cache invalidation scope boundary erasure",
                &candidates,
                false
            )[0]
            .id,
            "a"
        );
        assert_eq!(candidates[1].policy_multiplier, 0.5);
        assert!(rank::temporal_multiplier("episodic", 720.0, 1.0, 0.0) < 0.5);
        assert!(rank::temporal_multiplier("episodic", 720.0, 10.0, 0.0) > 0.5);
    }
}
