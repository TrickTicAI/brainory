//! Versioned durable memory work. References are resolved by the authority.
use super::{Fence, Scope};
use crate::Uuid;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const VERSION: u32 = 1;
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Purpose {
    Recall,
    Learning,
    Replay,
    Setup,
    Management,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SourceRef {
    pub family: String,
    pub id: String,
    pub revision: i64,
    pub lineage: Uuid,
    pub incarnation: Uuid,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Reference {
    pub scope: Scope,
    pub fence: Fence,
    pub egress_revision: i64,
    pub workspace_id: Option<Uuid>,
    pub observation_id: Option<Uuid>,
    pub sources: Vec<SourceRef>,
    pub purpose: Purpose,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Submission {
    pub version: u32,
    pub kind: String,
    pub reference: Reference,
    /// Opaque caller nonce, never a content hash.
    pub idempotency_key: Uuid,
    pub payload: Value,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Receipt {
    pub id: Uuid,
    pub revision: i64,
    pub state: String,
    pub reason: Option<String>,
    pub attempts: i32,
    pub checkpoint: i64,
    /// External dispatch may have occurred even if its acknowledgement was lost.
    pub dispatched: bool,
}
