//! D5 task context and delivery evidence. Explicit OwnedFixture selection only.
use crate::memory::{
    domain::Observation,
    store::items::{Access, Error, ItemStore, Result},
};
use memory_protocol::{
    memory::{context::*, jobs::SourceRef, Fence, Mode, Scope},
    Uuid,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::Row;
use std::sync::Arc;
mod adapters;
pub mod bounded;
pub mod compose;
mod composition;
mod delivery;
pub mod family;
mod http;
mod integrated;
mod kept;
mod reference;
mod sources;
pub(in crate::memory) mod standing;
#[cfg(test)]
mod tests;
mod workspaces;
#[derive(Clone)]
pub struct Context {
    pub store: ItemStore,
    pub bounded: Option<bounded::Worker>,
    pub retrieval: crate::memory::retrieval::Retrieval,
}
impl Context {
    pub fn new(store: ItemStore) -> Self {
        Self {
            bounded: None,
            retrieval: crate::memory::retrieval::Retrieval {
                store: store.clone(),
                provider: None,
            },
            store,
        }
    }
    async fn gate(&self, s: &Scope, f: &Fence) -> Result<Access> {
        let a = self.store.access(s, f, "recall", false).await?;
        if f.mode == Mode::Off {
            return Err(Error::Denied);
        }
        Ok(a)
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdapterSnapshot {
    pub subject_kind: String,
    pub subject_id: String,
    pub query: String,
    pub paths: Vec<String>,
    pub external_references: Vec<ExternalReference>,
    /// Owned, source-qualified history candidates; no unbounded domain tables.
    pub history: Vec<TaskContextReferenceCandidate>,
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct PackCopy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_standing: Option<PendingStanding>,
    pub pack: TaskContextPack,
    pub request: ComposeRequest,
    pub legacy_references: Vec<ExternalReference>,
    pub indexed_commits: Option<crate::memory::reference::Commits>,
    pub observed_commits: Option<crate::memory::reference::Commits>,
}

/// Internal transport claim, never serialized in the public pack. Old stored
/// packs have no pending claim and retain their original replay semantics.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct PendingStanding {
    session_id: Uuid,
    previous: String,
    digest: String,
}
