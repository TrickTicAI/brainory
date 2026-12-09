//! Requests carry desired operations, never caller identity or approval authority.
use super::*;
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposeEffect {
    pub request_key: String,
    pub system: SystemBinding,
    pub tool: String,
    pub verb: Capability,
    pub resource: String,
    pub payload: Value,
    /// None explicitly means unknown, never a wildcard revision match.
    pub source_revision: Option<String>,
    pub expires_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EffectPreview {
    pub intent: EffectIntent,
    pub tool: String,
    pub payload: Value,
    pub intent_digest: String,
    pub authority_digest: String,
    pub approval_required: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApproveEffect {
    pub preview_id: Uuid,
    pub effect_id: Uuid,
    pub revision: i64,
    pub intent_digest: String,
    pub authority_digest: String,
    pub expires_at: String,
}

/// Issued only to an authenticated person. A workload proposal is not this ticket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EffectApprovalPreview {
    pub preview_id: Uuid,
    pub expires_at: String,
    pub effect: EffectPreview,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalEffectState {
    Prepared,
    OutcomeUnknown,
    Submitted,
    Confirmed,
    Partial,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalEffectReceipt {
    pub effect_id: Uuid,
    pub intent_revision: i64,
    pub account_id: SystemAccountId,
    pub tool: String,
    pub provider_key: String,
    pub state: ExternalEffectState,
    pub object_id: Option<String>,
    pub provider_revision: Option<String>,
    pub observed_at: String,
    pub observation_source: String,
}
