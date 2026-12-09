//! Additive business applicability. Existing repository observation is unchanged.
use super::Mode;
use crate::{
    specialists::{ContextId, SystemAccountId},
    Uuid,
};
use serde::{Deserialize, Serialize};

pub const BUSINESS_CONTEXT_VERSION: &str = "ade.memory.business_context.v1";
/// ADE's mode does not attest the runtime's private memory behavior. Only a
/// negotiated, revision-bound observation can claim native enforcement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum NativeMemoryCoverage {
    Unavailable,
    Uncontrolled,
    Enforced {
        adapter_revision: String,
        mode: Mode,
    },
}
impl NativeMemoryCoverage {
    pub fn validate(&self) -> Result<(), &'static str> {
        if let Self::Enforced {
            adapter_revision, ..
        } = self
        {
            if adapter_revision.is_empty()
                || adapter_revision.len() > 256
                || adapter_revision.contains('\0')
            {
                return Err("invalid native memory coverage");
            }
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BusinessBoundaryRequest {
    pub version: u32,
    pub source_id: Uuid,
    pub source: BusinessApplicability,
    pub generation: Uuid,
    pub end: i64,
    pub uncertain: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BusinessResource {
    UserInput {
        input_version_id: Uuid,
    },
    Run {
        run_id: Uuid,
        attempt_id: Uuid,
    },
    ExternalObject {
        account_id: SystemAccountId,
        object_id: String,
        revision: Option<String>,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BusinessAttestation {
    OwnerImport {
        operator_id: Uuid,
    },
    Connector {
        connector_id: crate::specialists::ConnectorId,
        generation: i64,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BusinessApplicability {
    pub owner_id: Uuid,
    pub customer_id: Option<Uuid>,
    pub context_id: ContextId,
    pub context_revision: i64,
    pub grant_revision: i64,
    /// Uses existing memory source-incarnation/deletion fences.
    pub source_incarnation_id: Uuid,
    pub resource: BusinessResource,
    pub attestation: BusinessAttestation,
}
impl BusinessApplicability {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.context_revision < 1 || self.grant_revision < 1 {
            return Err("invalid business revisions");
        }
        if let BusinessAttestation::Connector { generation, .. } = self.attestation {
            if generation < 1 {
                return Err("invalid connector generation");
            }
        }
        if let BusinessResource::ExternalObject {
            object_id,
            revision,
            ..
        } = &self.resource
        {
            if object_id.is_empty()
                || object_id.len() > 1024
                || object_id.contains('\0')
                || revision
                    .as_ref()
                    .is_some_and(|r| r.is_empty() || r.len() > 256 || r.contains('\0'))
            {
                return Err("invalid external object");
            }
        }
        Ok(())
    }
    pub fn revision_known(&self) -> bool {
        !matches!(
            self.resource,
            BusinessResource::ExternalObject { revision: None, .. }
        )
    }
}
/// Most restrictive policy wins; no global-user fallback.
pub fn intersect_modes(modes: &[Mode]) -> Mode {
    if modes.is_empty() || modes.contains(&Mode::Off) {
        Mode::Off
    } else if modes.contains(&Mode::ReadOnly) {
        Mode::ReadOnly
    } else {
        Mode::Learn
    }
}
