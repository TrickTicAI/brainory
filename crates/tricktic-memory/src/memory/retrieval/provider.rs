//! Optional injection seam; no cloud implementation or implicit default.
use super::*;
#[derive(Clone, Debug)]
pub struct Embedding {
    pub space: ModelSpace,
    pub vector: Vec<f64>,
}
#[derive(Clone, Debug)]
pub struct Document {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub content: String,
}
#[async_trait::async_trait]
pub trait Provider: Send + Sync {
    fn jev_selector(&self) -> Option<crate::memory::providers::jev::Selector> {
        None
    }
    /// Scoped reranking is independent of an embedding model's score space.
    fn scoped_reranker(&self) -> Option<&crate::memory::providers::rerank::Rerank> {
        None
    }
    fn scoped_embeddings(&self) -> Option<&crate::memory::providers::registry::Providers> {
        None
    }
    fn space(&self) -> ModelSpace;
    fn cloud(&self) -> bool;
    async fn embed(&self, query: &str) -> std::result::Result<Embedding, ()>;
    /// IDs and text have already passed scope, applicability and policy gates.
    async fn rerank(
        &self,
        query: &str,
        documents: &[Document],
    ) -> std::result::Result<Vec<(String, f32)>, ()>;
}
pub fn compatible(e: &Embedding, space: &ModelSpace) -> bool {
    e.space == *space
        && e.vector.len() == space.dimensions
        && !e.vector.is_empty()
        && e.vector.len() <= 4096
        && e.vector.iter().all(|v| v.is_finite())
        && e.vector.iter().map(|v| v * v).sum::<f64>().is_finite()
        && e.vector.iter().any(|v| *v != 0.0)
}
