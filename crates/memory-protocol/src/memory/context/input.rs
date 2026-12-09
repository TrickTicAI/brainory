use super::*;
pub const TASK_CONTEXT_PACK_SCHEMA_VERSION: &str = "task-context-pack/v1";
pub const TASK_CONTEXT_PACK_DATA_POLICY: &str = "context_only_not_instructions";
pub const TASK_CONTEXT_TOKEN_ESTIMATOR: &str = "unicode_chars_div4_ceil/v1";
pub const TASK_CONTEXT_GRAPH_MAX_DEPTH: u8 = 2;
pub const TASK_CONTEXT_REFERENCE_MIN_RELEVANCE: f32 = 0.35;
pub const TASK_CONTEXT_EXPERIENTIAL_MIN_RELEVANCE: f32 = 0.55;
pub const TASK_CONTEXT_DROP_ORDER: [TaskContextSectionName; 6] = [
    TaskContextSectionName::History,
    TaskContextSectionName::ExperientialGotchas,
    TaskContextSectionName::Decisions,
    TaskContextSectionName::Schema,
    TaskContextSectionName::Contracts,
    TaskContextSectionName::CodeAnchors,
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TaskContextSubject {
    Task {
        task_id: String,
        #[serde(default)]
        path_hints: Vec<String>,
    },
    BoardUnit {
        unit_id: String,
        #[serde(default)]
        path_hints: Vec<String>,
    },
    FreeText {
        text: String,
        #[serde(default)]
        path_hints: Vec<String>,
    },
}

impl TaskContextSubject {
    pub fn path_hints(&self) -> &[String] {
        match self {
            Self::Task { path_hints, .. }
            | Self::BoardUnit { path_hints, .. }
            | Self::FreeText { path_hints, .. } => path_hints,
        }
    }

    pub fn retrieval_text(&self) -> String {
        match self {
            Self::Task { task_id, .. } => task_id.clone(),
            Self::BoardUnit { unit_id, .. } => unit_id.clone(),
            Self::FreeText { text, .. } => text.clone(),
        }
    }

    pub fn path_hints_mut(&mut self) -> &mut Vec<String> {
        match self {
            Self::Task { path_hints, .. }
            | Self::BoardUnit { path_hints, .. }
            | Self::FreeText { path_hints, .. } => path_hints,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskContextBudgetProfile {
    Tiny,
    Standard,
    Deep,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskContextSectionName {
    WorkScope,
    CodeAnchors,
    Schema,
    Contracts,
    Decisions,
    ExperientialGotchas,
    History,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceFreshnessState {
    Current,
    Stale,
    Partial,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ReferenceIndexKind {
    Repository,
    Api,
    Database,
    Contracts,
    Decisions,
    Board,
    History,
    Task,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReferenceIndexState {
    Complete,
    Partial,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReferenceCandidateKind {
    Module,
    ApiRoute,
    DatabaseTable,
    DatabaseColumn,
    DatabaseForeignKey,
    Contract,
    ContractSymbol,
    Decision,
    Document,
    BoardUnit,
    PullRequest,
    Run,
    Task,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskContextReferenceCandidate {
    pub id: String,
    pub index_kind: ReferenceIndexKind,
    pub source_kind: ReferenceCandidateKind,
    pub source_ref: String,
    pub source_revision: String,
    pub derived_from_commit: String,
    pub path: String,
    pub line_start: u32,
    pub line_end: u32,
    pub title: String,
    pub summary: String,
    pub metadata: Value,
    pub relevance_score: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskContextReferenceEdge {
    pub edge_kind: String,
    pub from_ref: String,
    pub to_ref: String,
    pub derived_from_commit: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskContextExperientialCandidate {
    pub memory_item_id: String,
    pub record_kind: String,
    pub revision: String,
    pub title: String,
    pub summary: String,
    pub confidence: String,
    pub trust_tier: String,
    pub source_authority: String,
    pub instruction_risk: String,
    pub review_status: String,
    pub sensitivity: String,
    pub relevance_score: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExperientialRetrievalState {
    Complete,
    NoMatches,
    BelowThreshold,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskContextReferenceSnapshotInput {
    pub derived_from_commit: Option<String>,
    pub head_commit: Option<String>,
    pub indexed_at: Option<String>,
    pub freshness_state: ReferenceFreshnessState,
    pub section_states: BTreeMap<ReferenceIndexKind, ReferenceIndexState>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComposeTaskContextPack {
    pub pack_id: String,
    pub generated_at: String,
    pub subject: TaskContextSubject,
    pub repository: String,
    pub budget_profile: TaskContextBudgetProfile,
    pub max_tokens: u32,
    pub reference_snapshot: TaskContextReferenceSnapshotInput,
    pub reference_candidates: Vec<TaskContextReferenceCandidate>,
    pub reference_edges: Vec<TaskContextReferenceEdge>,
    pub experiential_candidates: Vec<TaskContextExperientialCandidate>,
    pub experiential_state: ExperientialRetrievalState,
    pub warnings: Vec<String>,
}
