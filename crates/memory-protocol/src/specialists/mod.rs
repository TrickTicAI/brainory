//! Saved business roles. DTOs grant no runtime, tool or memory authority.
use crate::Uuid;
use serde::{Deserialize, Serialize};

mod configuration;
mod policy;
mod runtime;
pub use configuration::*;
pub use policy::*;
pub use runtime::*;

pub mod effects;
pub mod systems;
pub use effects::*;
pub use systems::*;

pub const CONTRACT_VERSION: &str = "ade.specialists.v1";
macro_rules! ids {
    ($($name:ident),+ $(,)?) => {$ (
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub Uuid);
    )+};
}
ids!(
    ContextId,
    SpecialistId,
    ConfigVersionId,
    RuntimeId,
    ConnectorId,
    RuntimeConnectionId,
    SystemAccountId,
    SystemConnectionId,
    AssetId,
    ResultId,
    ResultVersionId
);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextKind {
    Personal,
    Business,
    Client,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextSpec {
    pub name: String,
    pub kind: ContextKind,
    pub parent: Option<ContextId>,
    /// Optional mapping is a convenience, never business-source provenance.
    pub repository_id: Option<Uuid>,
}
impl ContextSpec {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.name.trim().is_empty() || self.name.len() > 200 || self.name.contains('\0') {
            return Err("invalid context name");
        }
        Ok(())
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Context {
    pub id: ContextId,
    pub revision: i64,
    pub spec: ContextSpec,
    pub archived: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveContext {
    /// None creates a server-issued identity; update requires its exact revision.
    pub id: Option<ContextId>,
    pub expected_revision: Option<i64>,
    pub spec: ContextSpec,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Specialist {
    pub id: SpecialistId,
    pub context_id: ContextId,
    pub revision: i64,
    pub version_id: ConfigVersionId,
    pub config: SpecialistConfig,
    pub archived: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveSpecialist {
    pub id: Option<SpecialistId>,
    pub expected_revision: Option<i64>,
    pub context_id: ContextId,
    pub config: SpecialistConfig,
}
