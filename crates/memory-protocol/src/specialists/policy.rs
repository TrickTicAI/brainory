use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    Run,
    MemoryRead,
    MemoryCapture,
    Read,
    Draft,
    Create,
    Update,
    Send,
    Publish,
    Delete,
}

/// Versioned reference, never a remote path, arbitrary URL or credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetReference {
    pub context_id: ContextId,
    pub asset_id: AssetId,
    pub result_id: ResultId,
    pub version_id: ResultVersionId,
}

/// C implements the actual tool-boundary decision. The model cannot supply an
/// approval bit. Changed bindings/revisions invalidate any prior decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EffectIntent {
    pub id: Uuid,
    pub revision: i64,
    pub run_id: Uuid,
    pub attempt_id: Uuid,
    pub effective: EffectiveConfiguration,
    pub system: SystemBinding,
    pub verb: Capability,
    pub resource: String,
    pub payload_sha256: String,
    pub source_revision: Option<String>,
    pub idempotency_key: String,
    pub expires_at: String,
}
