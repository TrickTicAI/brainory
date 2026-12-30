//! Private ADE adapter seam. Service credentials attest host/registry facts;
//! browser and agent credentials must never access this surface.
use super::{Fence, Scope};
use crate::{memory_client, specialists::EffectiveConfiguration, Uuid};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const VERSION: &str = "tricktic.memory.integration.v1";
pub const BUNDLE_VERSION: &str = "tricktic.memory.client_bundle.v1";
pub const CLIENT_CAPABILITY: &str = "memory.integrate_clients";
pub const BUSINESS_CAPABILITY: &str = "memory.integrate_business";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub contract_version: String,
    pub request_id: Uuid,
    pub scope: Scope,
    pub fence: Fence,
    pub operation: Operation,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Enroll {
        host_id: Uuid,
        daemon_id: Uuid,
        home: memory_client::Home,
        authority_origin: String,
    },
    Connection {
        host_id: Uuid,
        daemon_id: Uuid,
        online: bool,
    },
    PendingDelivery {
        command_id: Uuid,
    },
    Delivery {
        command_id: Uuid,
        daemon_id: Uuid,
    },
    Acknowledge {
        command_id: Uuid,
        daemon_id: Uuid,
        report: memory_client::Report,
    },
    DeliveryFailed {
        command_id: Uuid,
        daemon_id: Uuid,
        reason: DeliveryFailure,
    },
    BindWorkspace {
        client_id: Uuid,
        daemon_id: Uuid,
        workspace: AttestedWorkspace,
    },
    ObserveAttested {
        client_id: Uuid,
        daemon_id: Uuid,
        source_id: Uuid,
        observation: Observation,
    },
    EnrollBusiness {
        configuration: Box<EffectiveConfiguration>,
        native_coverage: super::business_context::NativeMemoryCoverage,
    },
}

// Delivery bodies contain private credentials. Deliberately no Debug.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub contract_version: String,
    pub request_id: Uuid,
    pub scope: Scope,
    pub fence: Fence,
    pub body: Value,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleManifest {
    pub contract_version: String,
    pub client_protocol_version: u32,
    pub sha256: String,
    pub canonical_bytes: usize,
    pub file_count: usize,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bundle {
    pub manifest: BundleManifest,
    pub files: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryFailure {
    Busy,
    Timeout,
    TransportLost,
    Rejected,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    pub id: Uuid,
    pub repository_id: Uuid,
    pub workspace_id: Uuid,
    pub host_id: Uuid,
    pub commit_oid: Option<String>,
    pub branch_ref: Option<String>,
    pub dirty: bool,
    pub source_sequence: i64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttestedSource {
    pub session_id: Uuid,
    pub observation: Observation,
    pub agent: String,
    pub client_version: u32,
    pub run_id: Option<Uuid>,
    pub incarnation: Uuid,
    pub lineage: Uuid,
    pub excluded: bool,
    pub internal: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttestedWorkspace {
    pub root: String,
    pub file_id: String,
    pub provider_session_id: String,
    pub transcript_roots: Vec<String>,
    pub source: AttestedSource,
}
