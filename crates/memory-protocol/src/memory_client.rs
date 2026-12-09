//! Private host commands. Home selection is attested by the enrolled daemon;
//! neither a browser path nor an agent-supplied account is authority.
use crate::{memory::Fence, Uuid};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const VERSION: u32 = 1;
pub const CAPABILITY: &str = "memory.client.v1";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Info {
    pub version: u32,
    pub home: Home,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Home {
    pub account: String,
    pub path: String,
    pub uid: u32,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Install,
    Repair,
    Refresh,
    Rotate,
    Revoke,
}

/// No Debug implementation: credential material must never enter command logs.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
    pub version: u32,
    pub request_id: Uuid,
    pub client_id: Uuid,
    pub binding_id: Uuid,
    pub action: Action,
    pub home: Home,
    pub generation: i64,
    pub fence: Fence,
    pub credential: Option<Credential>,
    #[serde(default)]
    pub workspaces: BTreeMap<String, Workspace>,
    #[serde(default)]
    pub transcript_roots: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workspace {
    pub workspace_id: Uuid,
    pub repository_id: Uuid,
    pub observation_id: Uuid,
    pub source_id: Uuid,
    pub session_id: String,
    pub agent: String,
    pub file_id: String,
    pub commit_oid: Option<String>,
    pub dirty: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Credential {
    pub id: Uuid,
    pub token: String,
    pub origin: String,
    pub expires_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Healthy,
    NotInstalled,
    Misconfigured,
    Unsupported,
    Revoked,
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Component {
    pub state: State,
    pub installed: bool,
    pub current: bool,
    /// Configuration evidence alone never proves successful live traffic.
    pub working: Option<bool>,
    /// The credential's expiry, so a repair can precede a lapse between reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub version: u32,
    pub client_id: Uuid,
    pub binding_id: Uuid,
    pub generation: i64,
    pub client_home: String,
    pub client_account: String,
    pub checked_at: i64,
    pub overall_state: State,
    pub bundle_revision: Option<String>,
    pub policy: Option<Fence>,
    pub credential_id: Option<Uuid>,
    pub components: BTreeMap<String, Component>,
    pub cleanup_complete: bool,
    #[serde(default)]
    pub workspaces: Vec<Workspace>,
    /// Sibling profiles in this home whose credential has expired; client
    /// profile selection skips them, losing only their own recall leg.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub degraded_profiles: Vec<Uuid>,
}

/// A reply never echoes the credential-bearing command.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub request_id: Uuid,
    pub report: Option<Report>,
    pub error: Option<String>,
}

impl Report {
    pub fn fresh(&self, now: i64) -> bool {
        self.checked_at <= now + 60 && self.checked_at >= now - 300
    }
}
