//! Versioned model modes; a surface connection alone is not mode readiness.
use super::Surface;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Distill,
    Reflection,
    Entities,
    Usefulness,
    Quality,
    ReflectionQuality,
    Correction,
    PromotionAudit,
    BoundedRecall,
    /// EX-185: which of a task start's best candidates the task needs.
    TaskStartChoice,
    /// EX-228: owner guidance read from each owner message with the agent
    /// turn before it (Cognee's feedback detection). Optional, off by default.
    Guidance,
}
impl Mode {
    /// Optional modes asked while an agent waits (recall time), never
    /// required by Writer setup: bounded recall and the task-start choice.
    pub fn recall_time(self) -> bool {
        matches!(self, Self::BoundedRecall | Self::TaskStartChoice)
    }
    /// Core learning modes required by existing Writer/Judge setup. BoundedRecall is optional.
    pub const ALL: [Self; 8] = [
        Self::Distill,
        Self::Reflection,
        Self::Entities,
        Self::Usefulness,
        Self::Quality,
        Self::ReflectionQuality,
        Self::Correction,
        Self::PromotionAudit,
    ];
    pub fn surface(self) -> Surface {
        match self {
            Self::Distill
            | Self::Reflection
            | Self::Entities
            | Self::BoundedRecall
            | Self::TaskStartChoice => Surface::Distill,
            Self::Usefulness => Surface::UsefulnessJudge,
            Self::Quality | Self::ReflectionQuality | Self::Correction | Self::Guidance => {
                Surface::DistillQualityJudge
            }
            Self::PromotionAudit => Surface::PromotionAuditJudge,
        }
    }
    pub fn schema_revision(self) -> &'static str {
        match self {
            Self::Distill => "memory.distill.v1",
            Self::Reflection => "memory.reflection.v1",
            Self::Entities => "memory.entities.v1",
            Self::Usefulness => "memory.usefulness.v1",
            Self::Quality => "memory.quality.v1",
            Self::ReflectionQuality => "memory.reflection_quality.v1",
            Self::Correction => "memory.correction.v1",
            Self::PromotionAudit => "memory.promotion_audit.v1",
            Self::BoundedRecall => "memory.bounded_recall.v1",
            Self::TaskStartChoice => "memory.task_start_choice.v1",
            Self::Guidance => "memory.guidance.v1",
        }
    }
    pub fn title(self) -> &'static str {
        match self {
            Self::Distill => "Useful fact extraction",
            Self::Reflection => "Cross-memory reflection",
            Self::Entities => "Entity extraction",
            Self::Usefulness => "Recalled memory usefulness",
            Self::Quality => "Candidate quality review",
            Self::ReflectionQuality => "Reflection quality review",
            Self::Correction => "Correction evidence review",
            Self::PromotionAudit => "Independent promotion audit",
            Self::BoundedRecall => "Bounded evidence recall",
            Self::TaskStartChoice => "Task-start memory choice",
            Self::Guidance => "Owner guidance detection",
        }
    }
    pub fn timeout_floor_ms(self) -> u32 {
        if self == Self::PromotionAudit {
            120_000
        } else {
            1_000
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Fallback {
    #[default]
    None,
    /// Explicit caller authorization for the accepted quality/audit heuristic.
    Heuristic,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub mode: Mode,
    pub schema_revision: String,
    pub evidence: Value,
    #[serde(default)]
    pub fallback: Fallback,
}
impl Request {
    pub fn new(mode: Mode, evidence: Value) -> Self {
        Self {
            mode,
            schema_revision: mode.schema_revision().into(),
            evidence,
            fallback: Fallback::None,
        }
    }
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Retention {
    ProviderPolicyUnknown,
    CollectionDenied,
    ZeroRetentionRoutingRequired,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Readiness {
    pub mode: Mode,
    pub surface: Surface,
    pub title: String,
    pub schema_revision: String,
    pub required: bool,
    pub state: String,
    pub message: String,
    pub next_action: String,
    pub checked_at: Option<String>,
    pub timeout_floor_ms: u32,
    pub retention: Option<Retention>,
}

/// Additive Settings endpoint; existing single-model role contracts are unchanged.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SetBackup {
    pub enabled: bool,
    /// Must name the role's freshly tested draft when enabling.
    pub choice: Option<String>,
}
