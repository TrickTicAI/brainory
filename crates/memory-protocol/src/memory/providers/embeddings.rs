//! Versioned spaces and explicit, previewed embedding work. No secret values.
use super::{Cost, Model};
use crate::{memory::retrieval::ModelSpace, Uuid};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Encoding {
    Query,
    Document,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdapterContract {
    pub provider: String,
    pub model: String,
    pub model_revision: String,
    pub catalog_revision: String,
    pub supported_dimensions: Vec<usize>,
    pub query_encoding: String,
    pub document_encoding: String,
    pub maximum_text_bytes: usize,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Encode {
    pub texts: Vec<String>,
    pub purpose: Encoding,
    pub dimensions: usize,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum Usage {
    Reported {
        input_tokens: u64,
        total_tokens: u64,
    },
    Unknown,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Encoded {
    pub space: String,
    pub vectors: Vec<Vec<f64>>,
    #[serde(default)]
    pub usage: Option<Usage>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct VectorSpace {
    pub id: Uuid,
    pub assignment_revision: i64,
    pub assignment: Model,
    pub encoding: ModelSpace,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub workspace_id: Option<Uuid>,
    pub observation_id: Option<Uuid>,
    #[serde(default)]
    pub item_ids: Vec<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewRequest {
    pub assignment_revision: i64,
    /// An already approved historical space may be repaired for rollback.
    #[serde(default)]
    pub space_id: Option<Uuid>,
    pub selection: Selection,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Work {
    pub eligible_items: usize,
    pub already_indexed: usize,
    pub provider_calls: usize,
    pub estimated_input_tokens: u64,
    pub cost: Cost,
    pub maximum_cost_microusd: Option<u64>,
    pub unknowns: Vec<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preview {
    pub id: Uuid,
    pub revision: i64,
    pub digest: String,
    pub expires_at: String,
    pub selection: Selection,
    pub target: ModelSpace,
    pub read_space: Option<Uuid>,
    pub work: Work,
    pub activation_allowed: bool,
    pub message: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Confirm {
    pub preview_id: Uuid,
    pub preview_revision: i64,
    pub digest: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShadowRequest {
    pub reindex_id: Uuid,
    pub query: String,
    pub top_k: u16,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Switch {
    pub space_id: Uuid,
    pub reindex_id: Uuid,
    pub shadow_id: Option<Uuid>,
    pub digest: String,
}
