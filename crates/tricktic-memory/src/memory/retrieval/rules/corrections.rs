//! Rank corrections independently of task-memory admission. Reuse the bounded,
//! authorized candidate pool and scores, including rows below the task floor.
//! The cache holds identities and scores only. Delivery rechecks each version.
use super::*;
use std::collections::{HashMap, HashSet};

pub(super) const PROJECT_BYTES: usize = 3500;
pub const LEXICAL_FLOOR: f64 = 0.25;
const SLOTS: usize = 6;
const SUPPORT: f32 = 0.40;

fn correction(r: &Record) -> bool {
    match r.applicability {
        Applicability::OwnerPreference => true,
        Applicability::Project { .. } => {
            r.metadata["source"] == "owner_correction"
                || r.tags
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .any(|tag| {
                        matches!(
                            tag.replace('_', "-").as_str(),
                            "correction"
                                | "rule"
                                | "preference"
                                | "owner-rule"
                                | "project-rule"
                                | "owner-correction"
                                | "user-correction"
                                | "owner-preference"
                                | "user-preference"
                                | "standing-rule"
                                | "user-feedback"
                                | "owner-feedback"
                        ) || (tag == "feedback" && r.source_authority == "owner")
                    })
        }
        _ => false,
    }
}

pub(super) fn anchors(task: &str) -> HashSet<String> {
    query::tokens(focus::task_text(task))
        .into_iter()
        .take(query::MAX_TERMS)
        .filter(|term| query::anchored(term, term))
        .collect()
}

pub(super) fn lexical(terms: &HashSet<String>, r: &Record) -> f64 {
    let words = query::tokens(&format!("{} {} {}", r.title, r.summary, r.content));
    let hits = words.iter().filter(|w| terms.contains(*w)).count();
    if hits == 0 || hits < terms.len().min(2) {
        return 0.0;
    }
    hits as f64 / terms.len() as f64
}

pub(in crate::memory::retrieval) fn rank(
    scope: &Scope,
    q: &Recall,
    scores: &[Ranked],
    records: &[(Record, Option<f32>)],
    superseded: &HashSet<String>,
) -> Vec<Ranked> {
    let by_id: HashMap<_, _> = records.iter().map(|(r, _)| (r.id.as_str(), r)).collect();
    let terms = anchors(&q.query);
    let fallback = !scores.iter().any(|s| s.rerank.is_some());
    let mut ranked = Vec::new();
    for row in scores {
        let Some(r) = by_id.get(row.id.as_str()) else {
            continue;
        };
        if row.candidate
            || !correction(r)
            || r.extensions.contains_key("durable_instruction")
            || automatic::foreign(r, q, scope)
            || superseded.contains(&r.id)
            || evidence::contradicted(r)
            || automatic::duplicate(r, &q.instruction_fingerprints)
            || domain::raw_secret_signal(&r.content).is_some()
        {
            continue;
        }
        let score = if fallback {
            let coverage = lexical(&terms, r);
            if coverage < LEXICAL_FLOOR {
                continue;
            }
            coverage as f32
        } else {
            let Some(score) = row.rerank else { continue };
            if !score.is_finite() || score < FLOOR as f32 {
                continue;
            }
            // Below the project acceptance bar, require independent
            // semantic support before surfacing a project correction.
            if scope.scope_type == "project"
                && score < SUPPORT
                && row.semantic.is_none_or(|v| v < SUPPORT)
            {
                continue;
            }
            score + 0.5 * row.semantic.unwrap_or_default()
        };
        ranked.push(Ranked {
            score,
            ..row.clone()
        });
    }
    ranked.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.id.cmp(&b.id)));
    ranked.truncate(if fallback { FALLBACK_RULES } else { SLOTS });
    ranked
}
