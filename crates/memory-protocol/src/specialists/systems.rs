//! References to existing credential authorities; these DTOs never carry keys.
use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialPurpose {
    Runtime,
    Model,
    BusinessSystem,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SystemCredentialSource {
    MemoryGrant {
        binding_id: Uuid,
        grant_id: Uuid,
        credential_id: Uuid,
        authority_epoch: i64,
    },
    /// Native custody is never exported or represented as enforced ADE custody.
    Native {
        runtime: RuntimeBinding,
    },
    Unavailable,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SystemCredentialReference {
    pub purpose: CredentialPurpose,
    pub generation: i64,
    pub source: SystemCredentialSource,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SystemAccountSpec {
    pub title: String,
    pub credential: SystemCredentialReference,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveSystemAccount {
    pub id: Option<SystemAccountId>,
    pub expected_revision: Option<i64>,
    pub spec: SystemAccountSpec,
    pub revoked: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemAccount {
    pub id: SystemAccountId,
    pub revision: i64,
    pub spec: SystemAccountSpec,
    pub revoked: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemTransport {
    Api,
    Mcp,
    Native,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SystemConnectionSource {
    Memory { binding_id: Uuid },
    Native { runtime: RuntimeBinding },
    Unavailable,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SystemConnectionSpec {
    pub title: String,
    pub account_id: SystemAccountId,
    pub account_revision: i64,
    pub transport: SystemTransport,
    pub source: SystemConnectionSource,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveSystemConnection {
    pub id: Option<SystemConnectionId>,
    pub expected_revision: Option<i64>,
    pub spec: SystemConnectionSpec,
    pub revoked: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemConnection {
    pub id: SystemConnectionId,
    pub revision: i64,
    pub spec: SystemConnectionSpec,
    pub revoked: bool,
    pub coverage: ToolCoverage,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemActionPolicy {
    Pregrant,
    ApprovalRequired,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SystemToolGrant {
    /// Canonical adapter tool name; no wildcard or prefix matching.
    pub tool: String,
    /// Exact adapter resource identity; no URL, path, glob or global fallback.
    pub resource: String,
    pub capabilities: Vec<Capability>,
    pub policy: SystemActionPolicy,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveSystemGrant {
    pub id: Option<Uuid>,
    pub expected_revision: Option<i64>,
    pub context_id: ContextId,
    pub specialist_id: SpecialistId,
    pub connection_id: SystemConnectionId,
    pub connection_revision: i64,
    pub tools: Vec<SystemToolGrant>,
    pub expires_at: i64,
    pub revoked: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemGrant {
    pub binding: SystemBinding,
    pub context_id: ContextId,
    pub specialist_id: SpecialistId,
    pub tools: Vec<SystemToolGrant>,
    pub expires_at: i64,
    pub revoked: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecialistSkillChoice {
    pub reference: SkillReference,
    pub name: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecialistToolChoice {
    pub binding: SystemBinding,
    pub tool: SystemToolGrant,
}
