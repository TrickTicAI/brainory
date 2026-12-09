//! Schema-versioned, scoped capture transport. IDs are issued by the authority.
use crate::Uuid;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const VERSION: u32 = 1;
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundaryRequest {
    pub version: u32,
    pub source_id: Uuid,
    pub observation_id: Uuid,
    pub generation: Uuid,
    pub end: i64,
    /// Unknown admission, restart, inode change or rewrite excludes the span.
    pub uncertain: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Boundary {
    pub version: u32,
    pub source_id: Uuid,
    pub admission_id: Option<Uuid>,
    pub generation: Uuid,
    pub start: i64,
    pub end: i64,
    pub policy_epochs: Vec<i64>,
    pub deletion_watermark: i64,
    pub expires_at: i64,
    pub reason: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Handoff {
    pub version: u32,
    pub admission_id: Uuid,
    pub source_id: Uuid,
    pub generation: Uuid,
    pub start: i64,
    pub end: i64,
    pub phase: String,
    pub summary: String,
    pub files_touched: Vec<String>,
    pub commands_run: Vec<String>,
    pub usage: Value,
    pub effort: Value,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub id: Uuid,
    pub source_id: Uuid,
    pub start: i64,
    pub end: i64,
    pub phase: String,
    pub replayed: bool,
}
