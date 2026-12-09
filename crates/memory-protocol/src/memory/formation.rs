//! Additive formation evidence, independent of graph extraction and execution.
use serde::{Deserialize, Serialize};

pub const VERSION: &str = "memory.formation.v1";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub source_id: String,
    pub quote: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Knowledge {
    pub version: String,
    pub category: String,
    pub state: String,
    /// Named subject/owner of the claim; never a substitute for binding scope.
    pub subject: String,
    pub claim: String,
    pub reasons: Vec<String>,
    pub alternatives: Vec<String>,
    pub conditions: Vec<String>,
    pub exceptions: Vec<String>,
    pub steps: Vec<String>,
    pub evidence: Vec<Evidence>,
}
impl Knowledge {
    pub fn valid(&self) -> bool {
        let text = |s: &str| !s.trim().is_empty() && s.len() <= 2000;
        self.version == VERSION
            && text(&self.subject)
            && text(&self.claim)
            && match self.category.as_str() {
                "decision" => {
                    matches!(self.state.as_str(), "accepted" | "proposed")
                        && !self.reasons.is_empty()
                }
                "cause_effect" => {
                    matches!(self.state.as_str(), "supported" | "uncertain")
                        && !self.conditions.is_empty()
                        && !self.reasons.is_empty()
                }
                "procedure" => self.state == "supported" && !self.steps.is_empty(),
                "fact" => matches!(self.state.as_str(), "supported" | "uncertain"),
                _ => false,
            }
            && [
                &self.reasons,
                &self.alternatives,
                &self.conditions,
                &self.exceptions,
                &self.steps,
            ]
            .into_iter()
            .all(|xs| xs.len() <= 12 && xs.iter().all(|s| text(s)))
            && !self.evidence.is_empty()
            && self.evidence.len() <= 12
            && self
                .evidence
                .iter()
                .all(|e| text(&e.source_id) && text(&e.quote))
    }

    /// Similar wording never authorizes collapsing different owners or exceptions.
    pub fn same_applicability(&self, other: &Self) -> bool {
        self.category == other.category
            && self.state == other.state
            && self.subject == other.subject
            && self.conditions == other.conditions
            && self.exceptions == other.exceptions
    }
}
