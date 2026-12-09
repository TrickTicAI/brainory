//! Rerank scores occupy a model-specific space, never the embedding score space.
use super::*;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Document {
    pub id: String,
    pub text: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub query: String,
    pub documents: Vec<Document>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Score {
    pub id: String,
    pub score: f64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Response {
    pub scores: Vec<Score>,
    #[serde(default)]
    pub usage: Option<super::embeddings::Usage>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sample {
    pub candidate_id: String,
    pub query: Option<String>,
    pub recall_id: String,
    pub signal: String,
    pub weight: f64,
    pub label_origin: String,
    pub purpose: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub workspace_id: Option<Uuid>,
    pub observation_id: Option<Uuid>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportRequest {
    pub selection: Selection,
    pub samples: Vec<Sample>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactRequest {
    pub export_id: Uuid,
    pub weights_sha256: String,
    pub model: Model,
    /// A bounded manifest of files in the owned offline bundle. No arbitrary
    /// server filesystem operations are implied by registering these names.
    pub files: std::collections::BTreeMap<String, String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    pub case_id: String,
    pub expected: bool,
    pub incumbent: f64,
    pub challenger: f64,
    pub incumbent_ms: u64,
    pub challenger_ms: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvaluationRequest {
    pub artifact_id: Uuid,
    pub fixture_sha256: String,
    pub fixture_revision: String,
    pub incumbent: Model,
    pub observations: Vec<Observation>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PromoteRequest {
    pub artifact_id: Uuid,
    pub evaluation_id: Uuid,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CalibrationObservation {
    pub case_id: String,
    pub expected: bool,
    pub score: f64,
    pub latency_ms: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CalibrationRequest {
    pub model: Model,
    pub fixture_sha256: String,
    pub fixture_revision: String,
    pub observations: Vec<CalibrationObservation>,
}
