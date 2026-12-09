//! Selector integration: independent decisions can override relevance only.
use super::*;
use crate::memory::providers::jev::{wire, Outcome, Settings};
use memory_protocol::memory::providers::jev::Mode;
use memory_protocol::memory::providers::jev::*;
use std::collections::HashSet;
mod shortlist;

pub(super) struct Attempt {
    pub settings: Settings,
    pub ids: Vec<(String, i64)>,
    pub report: Report,
    include: HashSet<String>,
    exclude: HashSet<String>,
}
impl Attempt {
    pub(super) fn prepare(
        settings: Settings,
        records: &[(Record, Option<f32>)],
        scores: &[Ranked],
        q: &Recall,
        scope: &Scope,
    ) -> Self {
        // A correction does not need to pass relevance to protect the old fact.
        let superseded = super::evidence::superseded(scores, records);
        let mut ids = Vec::new();
        let mut documents = Vec::new();
        let mut safety = 0;
        let mut oversized = 0;
        let mut safe = Vec::new();
        for score in scores {
            let Some((r, _)) = records.iter().find(|(r, _)| r.id == score.id) else {
                continue;
            };
            let conflict = r.entity_id.is_some()
                && r.attribute_key.is_some()
                && records.iter().any(|(other, _)| {
                    other.id != r.id
                        && other.entity_id == r.entity_id
                        && other.attribute_key == r.attribute_key
                        && !superseded.contains(&other.id)
                });
            if automatic::foreign(r, q, scope)
                || r.instruction_risk != "none"
                || evidence::contradicted(r)
                || superseded.contains(&r.id)
                || conflict
            {
                safety += 1;
                continue;
            }
            if r.title.len() + r.summary.len() + r.content.len() > wire::MAX_DOCUMENT {
                oversized += 1;
                continue;
            }
            safe.push(score);
        }
        for score in shortlist::order(safe, records, q, settings.config.max_candidates) {
            let Some((r, _)) = records.iter().find(|(r, _)| r.id == score.id) else {
                continue;
            };
            if ids.len() < settings.config.max_candidates {
                documents.push(wire::Candidate::from_record(r));
                if wire::request(&q.query, &documents).is_ok() {
                    ids.push((r.id.clone(), r.revision));
                } else {
                    documents.pop();
                }
            }
        }
        let unseen = records.len().saturating_sub(ids.len() + safety + oversized);
        let report = Report {
            mode: settings.config.mode,
            identity: Identity::new(settings.revision),
            state: "pending".into(),
            fallback: None,
            missingness: Missingness {
                authorized_candidates: records.len(),
                considered: ids.len(),
                withheld_safety: safety,
                oversized,
                unseen_candidates: unseen,
                outside_candidate_union: "unknown_bounded_sql_union".into(),
            },
            contributions: vec![],
            legacy_selected: vec![],
            preserved_empty: false,
            remaining_chars: 0,
            remaining_items: 0,
            remaining_latency_ms: 0,
            remaining_calls: None,
            remaining_spend_microusd: None,
            escalation: vec![
                "real_model_efficacy_unproven".into(),
                "outside_candidate_union_unseen".into(),
            ],
        };
        Self {
            settings,
            ids,
            report,
            include: HashSet::new(),
            exclude: HashSet::new(),
        }
    }
    pub(super) fn finish(
        &mut self,
        result: std::result::Result<Outcome, crate::memory::providers::registry::Error>,
    ) {
        match result {
            Ok(outcome) => {
                self.report.state = "decided".into();
                self.report.remaining_calls = Some(outcome.remaining_calls);
                self.report.remaining_spend_microusd = Some(outcome.remaining_spend);
                for answer in outcome.answers {
                    let confident = answer.confidence >= self.settings.config.confidence_floor
                        && answer.decision != Decision::Uncertain;
                    if confident && self.report.mode == Mode::Enabled {
                        match answer.decision {
                            Decision::Include => {
                                self.include.insert(answer.id.clone());
                            }
                            Decision::Exclude => {
                                self.exclude.insert(answer.id.clone());
                            }
                            Decision::Uncertain => {}
                        }
                    }
                    if !confident {
                        self.report.fallback =
                            Some("legacy_for_uncertain_or_low_confidence".into());
                    }
                    self.report.contributions.push(Contribution {
                        id: answer.id,
                        revision: answer.revision,
                        decision: answer.decision,
                        confidence: answer.confidence,
                        reason: if confident {
                            "jev_decision"
                        } else {
                            "legacy_uncertain"
                        }
                        .into(),
                        citation_ids: vec![],
                        delivered: false,
                    });
                }
            }
            Err(error) => {
                self.report.state = "fallback".into();
                self.report.fallback = Some(
                    match error {
                        crate::memory::providers::registry::Error::Timeout => "deadline",
                        crate::memory::providers::registry::Error::Quota => "allowance_exhausted",
                        crate::memory::providers::registry::Error::Denied => "policy_denied",
                        crate::memory::providers::registry::Error::Response => "invalid_response",
                        _ => "provider_unavailable",
                    }
                    .into(),
                );
            }
        }
    }
    pub(super) fn apply(
        &self,
        selected: &mut Vec<Ranked>,
        omitted: &mut Vec<Ranked>,
        all: &[Ranked],
    ) {
        selected.retain(|s| !self.exclude.contains(&s.id));
        for s in all {
            if self.include.contains(&s.id) && !selected.iter().any(|v| v.id == s.id) {
                selected.push(s.clone());
            }
        }
        let kept: HashSet<_> = selected.iter().map(|s| s.id.as_str()).collect();
        // Keep one omission per original record; lexical fallback may rebuild
        // selection, so deriving omissions avoids stale/duplicate entries.
        *omitted = all
            .iter()
            .filter(|s| !kept.contains(s.id.as_str()))
            .cloned()
            .collect();
    }
    pub(super) fn overrides(&self) -> bool {
        !self.include.is_empty() || !self.exclude.is_empty()
    }
    pub(super) fn retained(&self, id: &str) -> bool {
        self.include.contains(id)
    }
}
