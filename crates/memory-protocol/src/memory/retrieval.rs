//! Retrieval inputs are filters, never authorization claims.
use crate::Uuid;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    pub max_items: Option<usize>,
    pub max_chars: Option<usize>,
    pub max_tokens: Option<usize>,
    pub relevance_threshold: Option<f32>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FilterScope {
    #[serde(rename = "type")]
    pub scope_type: String,
    pub id: String,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Recall {
    pub query: String,
    /// Optional attested capture session; server checks ownership and exclusions.
    pub session_id: Option<Uuid>,
    #[serde(default)]
    pub automatic: bool,
    /// Restrictive filter: deliver only certified standing instructions, never task recall.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub standing_only: bool,
    pub query_source: Option<String>,
    /// Content-free correlation of a hook's project/global lookup legs. Never authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automatic_event_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub composition: Option<Composition>,
    /// Relevance hint only; never widens the authorized scope.
    pub project_context: Option<String>,
    /// SHA-256 instruction-chunk/v1 fingerprints; never instruction text.
    #[serde(default)]
    pub instruction_fingerprints: Vec<String>,
    pub scope: Option<FilterScope>,
    #[serde(default)]
    pub scopes: Vec<FilterScope>,
    #[serde(default)]
    pub budget: Budget,
    #[serde(default)]
    pub allowed_sensitivities: Vec<String>,
    #[serde(default)]
    pub include_content: bool,
    /// A hook requested the versioned bounded excerpt in MCP call metadata.
    /// This changes only the displayed line for a chooser-selected item.
    #[serde(skip)]
    pub chooser_excerpt: bool,
    pub entity_id: Option<String>,
    pub as_of: Option<String>,
    pub valid_at: Option<String>,
    pub workspace_id: Option<Uuid>,
    pub observation_id: Option<Uuid>,
    #[serde(default)]
    pub include_historical_workspaces: bool,
    pub relevance_threshold: Option<f32>,
    pub rerank: Option<Value>,
    /// EX-184: the owner rules of one kind of work, for work the task text
    /// did not name. Global scope and asked recall only; `?` lists the kinds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    /// Server-internal: a composed pack commits the standing session digest
    /// itself, after its final snapshot gate. Never accepted from clients.
    #[serde(skip)]
    pub defer_standing_commit: bool,
}
/// Full identity, not just a model name or vector dimension.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ModelSpace {
    pub model: String,
    pub revision: String,
    pub dimensions: usize,
    pub normalization: String,
    pub query_encoding: String,
    pub document_encoding: String,
    pub assignment_revision: i64,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Snapshot {
    pub scope: super::Scope,
    pub query_digest: String,
    pub configuration_revision: i64,
    pub source_revision: i64,
    pub build: String,
    pub model_space: Option<ModelSpace>,
    pub policy: super::Fence,
}

/// Server-issued measurement ticket. Independent scope authorization is required.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Composition {
    pub event_id: Uuid,
    pub ticket: Uuid,
}
