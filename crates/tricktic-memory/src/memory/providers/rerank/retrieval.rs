//! Explicit composition keeps embeddings and rerank assignments independent.
use super::*;
use crate::memory::retrieval::provider;
use memory_protocol::memory::retrieval::ModelSpace;
use std::sync::Arc;
pub struct RetrievalProvider {
    pub rerank: Rerank,
    pub embedding: Option<Arc<dyn provider::Provider>>,
    pub space: ModelSpace,
}
#[async_trait::async_trait]
impl provider::Provider for RetrievalProvider {
    fn jev_selector(&self) -> Option<crate::memory::providers::jev::Selector> {
        Some(crate::memory::providers::jev::Selector::new(
            self.rerank.providers.clone(),
        ))
    }
    fn scoped_reranker(&self) -> Option<&Rerank> {
        Some(&self.rerank)
    }
    fn scoped_embeddings(&self) -> Option<&Providers> {
        if self.embedding.is_none() {
            Some(&self.rerank.providers)
        } else {
            None
        }
    }
    fn space(&self) -> ModelSpace {
        self.embedding
            .as_ref()
            .map_or_else(|| self.space.clone(), |p| p.space())
    }
    fn cloud(&self) -> bool {
        self.embedding.as_ref().is_some_and(|p| p.cloud())
    }
    async fn embed(&self, q: &str) -> std::result::Result<provider::Embedding, ()> {
        if let Some(p) = &self.embedding {
            p.embed(q).await
        } else {
            Err(())
        }
    }
    async fn rerank(
        &self,
        _: &str,
        _: &[provider::Document],
    ) -> std::result::Result<Vec<(String, f32)>, ()> {
        Err(())
    }
}

impl RetrievalProvider {
    /// The sentinel is never used for a query: scoped embeddings resolve the
    /// approved read space afresh. Unscoped legacy calls remain unavailable.
    pub fn scoped(rerank: Rerank) -> Self {
        Self {
            rerank,
            embedding: None,
            space: ModelSpace {
                model: "scoped-read-space-required".into(),
                revision: "none".into(),
                dimensions: 0,
                normalization: "none".into(),
                query_encoding: "none".into(),
                document_encoding: "none".into(),
                assignment_revision: 0,
            },
        }
    }
}
