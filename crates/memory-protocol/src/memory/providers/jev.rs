//! Independent decision space. Confidence is never a retrieval/reranker score.
use super::CredentialRef;
use serde::{Deserialize, Serialize};

pub const CONTRACT: &str = "memory.jev-selection/v1";
pub const CALIBRATION: &str = "memory.jev-confidence/v1-unvalidated";
pub const MODEL: &str = "jev-1.14.0";
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Off,
    Diagnostic,
    Enabled,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub mode: Mode,
    pub credential: Option<CredentialRef>,
    pub confidence_floor: f64,
    pub max_candidates: usize,
    pub deadline_ms: u64,
    /// Lifetime allowance for this binding, including unknown/cancelled calls.
    pub call_limit: u64,
    pub spend_limit_microusd: u64,
    /// Explicit owner supplied upper price, not a guessed vendor price.
    pub microusd_per_million_input_tokens: u64,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            mode: Mode::Off,
            credential: None,
            confidence_floor: 0.9,
            max_candidates: 8,
            deadline_ms: 800,
            call_limit: 0,
            spend_limit_microusd: 0,
            microusd_per_million_input_tokens: 0,
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Identity {
    pub provider: String,
    pub model: String,
    pub contract: String,
    pub calibration: String,
    pub configuration_revision: i64,
}
impl Identity {
    pub fn new(revision: i64) -> Self {
        Self {
            provider: "jev".into(),
            model: MODEL.into(),
            contract: CONTRACT.into(),
            calibration: CALIBRATION.into(),
            configuration_revision: revision,
        }
    }
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Include,
    Exclude,
    Uncertain,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Answer {
    pub id: String,
    pub revision: i64,
    pub decision: Decision,
    pub confidence: f64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Contribution {
    pub id: String,
    pub revision: i64,
    pub decision: Decision,
    pub confidence: f64,
    pub reason: String,
    /// IDs of original citations; their full authorized data stays on the item.
    pub citation_ids: Vec<String>,
    pub delivered: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Missingness {
    pub authorized_candidates: usize,
    pub considered: usize,
    pub withheld_safety: usize,
    pub oversized: usize,
    pub unseen_candidates: usize,
    /// SQL's lexical/vector/exact bounded union cannot establish full recall.
    pub outside_candidate_union: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Report {
    pub mode: Mode,
    pub identity: Identity,
    pub state: String,
    pub fallback: Option<String>,
    pub missingness: Missingness,
    pub contributions: Vec<Contribution>,
    pub legacy_selected: Vec<String>,
    pub preserved_empty: bool,
    pub remaining_chars: usize,
    pub remaining_items: usize,
    pub remaining_latency_ms: u64,
    pub remaining_calls: Option<u64>,
    pub remaining_spend_microusd: Option<u64>,
    pub escalation: Vec<String>,
}
