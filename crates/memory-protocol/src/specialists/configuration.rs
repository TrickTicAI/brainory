use super::*;
use crate::memory::Mode;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingsAuthority {
    Native,
    AdeOverlay,
    AdeOwnedInstall,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeBinding {
    pub runtime_id: RuntimeId,
    pub runtime_generation: i64,
    pub connector_id: ConnectorId,
    pub connector_generation: i64,
    pub connection_id: RuntimeConnectionId,
    pub connection_revision: i64,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SystemBinding {
    pub account_id: SystemAccountId,
    pub connection_id: SystemConnectionId,
    pub connection_revision: i64,
    pub grant_id: Uuid,
    pub grant_revision: i64,
    pub capabilities: Vec<Capability>,
    pub coverage: ToolCoverage,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCoverage {
    EnforcedAtToolBoundary,
    NativeUncontrolled,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillReference {
    pub skill_id: Uuid,
    pub revision: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpecialistConfig {
    pub title: String,
    pub instructions: String,
    pub input_schema: String,
    pub output_schema: String,
    /// A disconnected draft is a valid saved role, never a ready runtime.
    pub runtime: Option<RuntimeBinding>,
    pub systems: Vec<SystemBinding>,
    pub skills: Vec<SkillReference>,
    pub model: Option<String>,
    pub native_profile: Option<String>,
    pub settings_authority: SettingsAuthority,
    pub memory_mode: Mode,
    pub policy_revision: i64,
    pub requested_capabilities: Vec<Capability>,
}
impl SpecialistConfig {
    pub fn validate(&self) -> Result<(), &'static str> {
        for (s, max) in [
            (&self.title, 200),
            (&self.instructions, 24576),
            (&self.input_schema, 256),
            (&self.output_schema, 256),
        ] {
            if s.trim().is_empty() || s.len() > max || s.contains('\0') {
                return Err("invalid specialist configuration");
            }
        }
        if self.policy_revision < 1
            || self.systems.len() > 32
            || self.skills.len() > 64
            || self.requested_capabilities.len() > 16
            || self
                .model
                .as_ref()
                .is_some_and(|s| s.is_empty() || s.len() > 256 || s.contains('\0'))
            || self
                .native_profile
                .as_ref()
                .is_some_and(|s| s.is_empty() || s.len() > 256 || s.contains('\0'))
        {
            return Err("invalid specialist policy or limits");
        }
        if self.runtime.as_ref().is_some_and(|r| {
            r.runtime_generation < 1 || r.connector_generation < 1 || r.connection_revision < 1
        }) || self
            .systems
            .iter()
            .any(|s| s.connection_revision < 1 || s.grant_revision < 1 || s.capabilities.len() > 16)
        {
            return Err("invalid connection revisions");
        }
        Ok(())
    }
}

/// Admission evidence, not a grant. B resolves route identity; C resolves live
/// grants. Active work intersects current authority with this frozen ceiling.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EffectiveConfiguration {
    pub owner_id: Uuid,
    pub customer_id: Option<Uuid>,
    pub context_id: ContextId,
    pub context_revision: i64,
    pub context_grant_revision: i64,
    pub specialist_id: SpecialistId,
    pub config_version_id: ConfigVersionId,
    pub config_revision: i64,
    pub config: SpecialistConfig,
    pub allowed_capabilities: Vec<Capability>,
}
impl EffectiveConfiguration {
    pub fn permits(&self, capability: &Capability, live: &[Capability]) -> bool {
        self.allowed_capabilities.contains(capability) && live.contains(capability)
    }
}
