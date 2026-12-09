//! Memory-only model assignments. Credentials are opaque, versioned references.
use crate::Uuid;
use serde::{Deserialize, Serialize};

pub mod embeddings;
pub mod generation;
pub mod rerank;
pub mod roles;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Surface {
    #[serde(rename = "memory.embedding")]
    Embedding,
    #[serde(rename = "memory.rerank")]
    Rerank,
    #[serde(rename = "memory.learned_rerank")]
    LearnedRerank,
    #[serde(rename = "memory.query_expansion")]
    QueryExpansion,
    #[serde(rename = "memory.distill")]
    Distill,
    #[serde(rename = "memory.usefulness_judge")]
    UsefulnessJudge,
    #[serde(rename = "memory.distill_quality_judge")]
    DistillQualityJudge,
    #[serde(rename = "memory.auto_promotion_audit_judge")]
    PromotionAuditJudge,
}
impl Surface {
    pub fn title(self) -> &'static str {
        match self {
            Self::Embedding => "Memory embeddings",
            Self::Rerank => "Recall ranking",
            Self::LearnedRerank => "Optional trained reranker",
            Self::QueryExpansion => "Recall query expansion",
            Self::Distill => "Useful fact extraction",
            Self::UsefulnessJudge => "Recalled memory usefulness",
            Self::DistillQualityJudge => "Candidate quality review",
            Self::PromotionAuditJudge => "Independent promotion audit",
        }
    }
    pub const ALL: [Self; 8] = [
        Self::Embedding,
        Self::Rerank,
        Self::LearnedRerank,
        Self::QueryExpansion,
        Self::Distill,
        Self::UsefulnessJudge,
        Self::DistillQualityJudge,
        Self::PromotionAuditJudge,
    ];
    pub fn key(self) -> &'static str {
        match self {
            Self::Embedding => "memory.embedding",
            Self::Rerank => "memory.rerank",
            Self::LearnedRerank => "memory.learned_rerank",
            Self::QueryExpansion => "memory.query_expansion",
            Self::Distill => "memory.distill",
            Self::UsefulnessJudge => "memory.usefulness_judge",
            Self::DistillQualityJudge => "memory.distill_quality_judge",
            Self::PromotionAuditJudge => "memory.auto_promotion_audit_judge",
        }
    }
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    Embedding,
    Rerank,
    StructuredGeneration,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Placement {
    Local,
    SelfHosted,
    Cloud,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CredentialRef {
    pub id: Uuid,
    pub revision: i64,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Model {
    pub provider: String,
    pub model: String,
    pub model_revision: String,
    pub catalog_revision: String,
    #[serde(default)]
    pub parameters: std::collections::BTreeMap<String, serde_json::Value>,
    pub capability: Capability,
    pub placement: Placement,
    pub endpoint: String,
    pub region: String,
    pub credential: Option<CredentialRef>,
    /// Immutable encoding identity; changing this never initiates reindex.
    pub space: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum Assignment {
    Unconfigured,
    Deterministic,
    Model { selection: Box<Model> },
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub requests_per_hour: u32,
    pub concurrency: u16,
    /// Stored and returned for the policies that hold one. Never enforced:
    /// the service has no dollar ceiling (ADR 0005).
    pub spend_microusd_per_hour: u64,
    pub max_attempts: u8,
    pub timeout_ms: u32,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub cloud_allowed: bool,
    pub endpoints: Vec<String>,
    pub regions: Vec<String>,
    pub sensitivities: Vec<String>,
    /// Body capture remains unsupported, and must be false.
    pub diagnostic_body_capture: bool,
    pub limits: Limits,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum Cost {
    Observed { microusd: u64 },
    Estimated { microusd: u64 },
    Unknown,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Readiness {
    pub surface: Surface,
    pub title: String,
    pub revision: i64,
    pub active_revision: i64,
    pub active: Assignment,
    pub draft: Option<Assignment>,
    pub required: bool,
    pub state: String,
    pub message: String,
    pub next_action: String,
    pub checked_at: Option<String>,
    pub draft_state: Option<String>,
    pub draft_checked_at: Option<String>,
}

pub mod jev;
