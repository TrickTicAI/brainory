use super::*;
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskContextPack {
    pub schema_version: String,
    pub pack_id: String,
    pub data_policy: String,
    pub subject: TaskContextSubject,
    pub generated_at: String,
    pub reference_snapshot: TaskContextReferenceSnapshot,
    pub budget: TaskContextPackBudget,
    pub sections: TaskContextSections,
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recall_composition: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskContextReferenceSnapshot {
    pub repository: String,
    pub derived_from_commit: Option<String>,
    pub head_commit: Option<String>,
    pub indexed_at: Option<String>,
    pub freshness_state: ReferenceFreshnessState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskContextPackBudget {
    pub profile: TaskContextBudgetProfile,
    pub estimator: String,
    pub max_tokens: u32,
    pub used_tokens: u32,
    pub truncated: bool,
    pub drop_order: Vec<TaskContextSectionName>,
    pub section_allocations: TaskContextSectionAllocations,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskContextSectionAllocations {
    pub work_scope: u32,
    pub code_anchors: u32,
    pub schema: u32,
    pub contracts: u32,
    pub decisions: u32,
    pub experiential_gotchas: u32,
    pub history: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskContextSectionStatus {
    Complete,
    Partial,
    Empty,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskContextSectionReason {
    NoMatches,
    BelowThreshold,
    Unauthorized,
    NotApplicable,
    SourceUnavailable,
    StaleIndex,
    BudgetExhausted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskContextSectionBudget {
    pub allocated_tokens: u32,
    pub used_tokens: u32,
    pub omitted_entries: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(bound(
    serialize = "T: Serialize",
    deserialize = "T: serde::de::DeserializeOwned"
))]
#[serde(deny_unknown_fields)]
pub struct TaskContextSection<T> {
    pub status: TaskContextSectionStatus,
    pub status_reason: Option<TaskContextSectionReason>,
    pub budget: TaskContextSectionBudget,
    pub entries: Vec<T>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskContextSections {
    pub work_scope: TaskContextSection<WorkScopeEntry>,
    pub code_anchors: TaskContextSection<CodeAnchorEntry>,
    pub schema: TaskContextSection<SchemaEntry>,
    pub contracts: TaskContextSection<ContractEntry>,
    pub decisions: TaskContextSection<DecisionEntry>,
    pub experiential_gotchas: TaskContextSection<ExperientialEntry>,
    pub history: TaskContextSection<HistoryEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskContextPlane {
    Reference,
    Experiential,
    History,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceProvenanceKind {
    RepositoryFile,
    Migration,
    Contract,
    Adr,
    DecisionLedger,
    BoardCard,
    Task,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferenceProvenance {
    pub plane: TaskContextPlane,
    pub source_kind: ReferenceProvenanceKind,
    pub source_ref: String,
    pub revision: String,
    pub derived_from_commit: String,
    pub path: Option<String>,
    pub line_start: Option<u32>,
    pub line_end: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExperientialProvenance {
    pub plane: TaskContextPlane,
    pub source_kind: String,
    pub source_ref: String,
    pub revision: String,
    pub derived_from_commit: Option<String>,
    pub path: Option<String>,
    pub line_start: Option<u32>,
    pub line_end: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryProvenanceKind {
    PullRequest,
    Run,
    DomainEvent,
    BoardCard,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryProvenance {
    pub plane: TaskContextPlane,
    pub source_kind: HistoryProvenanceKind,
    pub source_ref: String,
    pub revision: String,
    pub derived_from_commit: String,
    pub path: Option<String>,
    pub line_start: Option<u32>,
    pub line_end: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkScopeAccess {
    Owned,
    Forbidden,
    Hint,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkScopeEntry {
    pub entry_id: String,
    pub plane: TaskContextPlane,
    pub path: String,
    pub access: WorkScopeAccess,
    pub pattern: bool,
    pub summary: String,
    pub relevance_score: f32,
    pub token_estimate: u32,
    pub provenance: Vec<ReferenceProvenance>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodeAnchorRelationship {
    Declaration,
    RouteHandler,
    ModuleImport,
    WorkspaceMember,
    CallSite,
    Test,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodeAnchorEntry {
    pub entry_id: String,
    pub plane: TaskContextPlane,
    pub path: String,
    pub line_start: u32,
    pub line_end: u32,
    pub symbol: Option<String>,
    pub relationship: CodeAnchorRelationship,
    pub summary: String,
    pub relevance_score: f32,
    pub token_estimate: u32,
    pub provenance: Vec<ReferenceProvenance>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SchemaObjectKind {
    Table,
    View,
    Column,
    ForeignKey,
    Enum,
    Index,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchemaEntry {
    pub entry_id: String,
    pub plane: TaskContextPlane,
    pub object_kind: SchemaObjectKind,
    pub object_name: String,
    pub definition: String,
    pub relevance_score: f32,
    pub token_estimate: u32,
    pub provenance: Vec<ReferenceProvenance>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContractEntry {
    pub entry_id: String,
    pub plane: TaskContextPlane,
    pub contract_id: String,
    pub version: String,
    pub path: String,
    pub symbol: Option<String>,
    pub summary: String,
    pub relevance_score: f32,
    pub token_estimate: u32,
    pub provenance: Vec<ReferenceProvenance>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionKind {
    Adr,
    Decision,
    CanonicalDoc,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionEntry {
    pub entry_id: String,
    pub plane: TaskContextPlane,
    pub decision_kind: DecisionKind,
    pub decision_id: String,
    pub status: String,
    pub path: String,
    pub summary: String,
    pub relevance_score: f32,
    pub token_estimate: u32,
    pub provenance: Vec<ReferenceProvenance>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExperientialEntry {
    pub entry_id: String,
    pub plane: TaskContextPlane,
    pub memory_item_id: String,
    pub record_kind: String,
    pub title: String,
    pub summary: String,
    pub confidence: String,
    pub trust_tier: String,
    pub source_authority: String,
    pub instruction_risk: String,
    pub review_status: String,
    pub sensitivity: String,
    pub instruction_boundary: String,
    pub relevance_score: f32,
    pub token_estimate: u32,
    pub provenance: Vec<ExperientialProvenance>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryKind {
    PullRequest,
    Run,
    DomainEvent,
    BoardEvent,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryEntry {
    pub entry_id: String,
    pub plane: TaskContextPlane,
    pub history_kind: HistoryKind,
    pub history_id: String,
    pub occurred_at: String,
    pub summary: String,
    pub touched_paths: Vec<String>,
    pub relevance_score: f32,
    pub token_estimate: u32,
    pub provenance: Vec<HistoryProvenance>,
}
