use super::*;
use crate::Uuid;
/// Filter choices. Source/workspace identity is verified from enrolled host records.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComposeRequest {
    /// Caller provenance, never an authorization claim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<Uuid>,
    pub subject: TaskContextSubject,
    #[serde(default)]
    pub repository: String,
    #[serde(default = "custom_profile")]
    pub profile: TaskContextBudgetProfile,
    pub max_tokens: u32,
    pub as_of: Option<String>,
    pub source_id: Option<Uuid>,
    pub observation_id: Option<Uuid>,
    #[serde(default)]
    pub allowed_sensitivities: Vec<String>,
    #[serde(default)]
    pub include_historical_workspaces: bool,
    /// Fetched without the agent asking (prompt hook, proactive surface). Its
    /// recall receipt is recorded as automatic rather than deliberate use;
    /// selection is unchanged.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub automatic: bool,
    /// Optional first-task/change boundary. Omission preserves direct recall.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounded_recall: Option<BoundedRecallBoundary>,
    /// Explicit compatible-client opt in; absent preserves the v1 pack path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recall_composition: Option<RecallCompositionRequest>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ExternalReference {
    pub origin_system: String,
    pub object_type: String,
    pub object_id: String,
    pub unavailable_reason: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DeliveryRequest {
    pub pack_id: String,
    pub source_id: Uuid,
    pub observation_id: Uuid,
    pub surface: String,
    pub sequence: i64,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReadyEvent {
    pub sequence: i64,
    pub kind: String,
    pub tool_name: String,
    pub target: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReadyEvidence {
    pub pack_id: String,
    pub delivery_id: Uuid,
    pub source_id: Uuid,
    pub observation_id: Uuid,
    pub transcript_complete_through_first_edit: bool,
    pub events: Vec<ReadyEvent>,
    pub handoff_id: Option<Uuid>,
}
/// Frozen proactive inputs plus attested ADE workspace filters.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProactiveRequest {
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub commands: Vec<String>,
    #[serde(default)]
    pub entities: Vec<String>,
    pub text: Option<String>,
    pub scope: Option<super::super::retrieval::FilterScope>,
    #[serde(default)]
    pub entity_ids: Vec<String>,
    pub limit: Option<i64>,
    pub relevance_threshold: Option<f32>,
    #[serde(default)]
    pub allowed_sensitivities: Vec<String>,
    pub source_id: Option<Uuid>,
    pub observation_id: Option<Uuid>,
}

fn custom_profile() -> TaskContextBudgetProfile {
    TaskContextBudgetProfile::Custom
}

/// Monotonic session boundary; the server verifies workspace and scope itself.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundedRecallBoundary {
    pub task_id: Uuid,
    pub sequence: i64,
    pub trigger: RecallTrigger,
    /// The caller may flag contradictory direct evidence, never grant access.
    #[serde(default)]
    pub contradictory: bool,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RecallTrigger {
    TaskStart,
    TaskChange,
    Refresh,
    Disabled,
    Untrusted,
    NoTask,
}

/// One automatic delivery, bounded in conservative UTF-8 bytes and elapsed time.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecallCompositionRequest {
    pub version: String,
    pub max_bytes: usize,
    /// Owner policy negotiated by an enrolled source; checked again at delivery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_revision: Option<i64>,
    #[serde(default)]
    pub instruction_fingerprints: Vec<String>,
}
pub const RECALL_COMPOSITION_VERSION: &str = "memory.recall-composition/v1";
