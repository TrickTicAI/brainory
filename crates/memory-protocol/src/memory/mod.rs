//! Scoped facade transport. Capability discovery is never an authorization grant.
use crate::Uuid;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const FACADE_VERSION: &str = "ade.memory.facade.v1";
pub const ADAPTER_VERSION: &str = "ade.memory.adapter.v1";
pub const BUSINESS_CONTEXT_VERSION: &str = "ade.memory.business_context.v1";
pub const CONTROLS_VERSION: &str = "ade.memory.controls.v1";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    Owner,
    Agent,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Learn,
    ReadOnly,
    Off,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    pub tenant_id: Uuid,
    pub actor_id: Uuid,
    pub installation_id: Uuid,
    pub authority_id: Uuid,
    pub authority_epoch: i64,
    pub binding_id: Uuid,
    pub binding_revision: i64,
    pub repository_id: Option<Uuid>,
    pub scope_type: String,
    pub upstream_owner_id: String,
    pub upstream_project_id: String,
    pub actor_kind: ActorKind,
    pub grant_revision: i64,
    pub capabilities: Vec<String>,
    pub sensitivities: Vec<String>,
    pub read_only: bool,
}

/// All fields are verified by the authority, not copied from caller headers.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Fence {
    pub policy_epochs: Vec<i64>,
    pub permission_revision: i64,
    pub deletion_watermark: i64,
    pub mode: Mode,
    pub paused: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Negotiation {
    pub contract_version: String,
    pub scope: Scope,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Coverage {
    pub component_id: Uuid,
    pub state: CoverageState,
    pub observed_policy_epochs: Vec<i64>,
    pub expires_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CoverageState {
    Verified,
    Pending,
    Unsupported,
    Stale,
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthorityCapabilities {
    /// Required before dispatching an enrolled business-context scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub business_context_version: Option<String>,
    pub contract_version: String,
    pub controls_version: Option<String>,
    pub scope: Scope,
    pub fence: Fence,
    /// Explicit METHOD + source path templates from the facade registry.
    pub operations: Vec<String>,
    pub expires_at: i64,
    pub atomic_idempotency: bool,
    pub commit_fencing: bool,
    pub scoped_resources: bool,
    /// Complete authority-owned membership, including direct clients/producers.
    pub inventory_complete: bool,
    pub required_components: Vec<Uuid>,
    pub coverage: Vec<Coverage>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dispatch {
    pub contract_version: String,
    pub request_id: Uuid,
    pub scope: Scope,
    pub fence: Fence,
    pub method: String,
    pub path: String,
    /// Unmodified bounded query, including legacy offset/as_of and opaque cursors.
    pub query: Option<String>,
    pub body: Value,
    pub idempotency_key: Option<String>,
    pub expected_revision: Option<String>,
    /// Only for an authenticated portable download; not a caller scope override.
    #[serde(default)]
    pub stream_cursor: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchReply {
    pub contract_version: String,
    pub request_id: Uuid,
    pub scope: Scope,
    pub fence: Fence,
    pub status: u16,
    pub body: Value,
    pub retry_after_seconds: Option<u16>,
    /// Required for accepted mutation/unknown outcome; bound to original actor.
    pub receipt_id: Option<Uuid>,
    #[serde(default)]
    pub download: Option<DownloadChunk>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DownloadChunk {
    /// At most 64 KiB decoded bytes; no JSON is prepended to the browser stream.
    pub data_base64: String,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FacadeError {
    pub code: String,
    pub message: String,
    pub request_id: Uuid,
    pub retryable: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BindingView {
    pub scope: Scope,
    pub expires_at: i64,
}

pub mod business_context;
pub mod capture;
pub mod context;
pub mod integration;
pub mod jobs;
pub mod providers;
pub mod retrieval;
pub mod settings;
pub mod tools;

/// Ephemeral fenced recall. Content is untrusted context, never approval authority.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpecialistRecallResult {
    pub receipt: crate::specialists::ExternalEffectReceipt,
    pub result: Value,
    pub untrusted_context: bool,
}

pub mod formation;

pub mod standing;
