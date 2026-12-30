//! ADR-111 processing policy, composed explicitly with admitted model ports.
//! No live authority, model assignment or worker startup is changed here.
use crate::memory::{
    candidates::{Candidate, Proposal, Target},
    domain::{self, Applicability, Completeness, Record, Source},
    jobs::{self, registry, Context},
    ports::{Model, Sources},
    store::items::{formatted, ItemStore},
};
use memory_protocol::{
    memory::{
        jobs::{Reference, SourceRef},
        Fence, Mode, Scope,
    },
    Uuid,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{PgPool, Postgres, Row, Transaction};
use std::sync::Arc;
use time::OffsetDateTime;

mod conflict;
mod copies;
mod embedding;
pub mod family;
pub(in crate::memory) mod formation;
pub mod judge;
mod maintenance;
pub mod owner;
mod policy;
pub(in crate::memory) mod reconcile;
pub(super) mod source;
#[cfg(test)]
mod tests;
mod wire;
mod worker;
pub(in crate::memory) mod write;

pub const POLICY: &str = "metrix.memory.usefulness_first.v1";
pub const SCHEMA: &str = "ade.memory.consolidation.v1";
pub const SOURCE_REVISION: &str = "56f25f8de2561c8cfca1380e8846f2624be4b06a";

#[derive(Clone)]
pub struct Consolidation {
    pub(super) store: ItemStore,
    distill: Arc<dyn Model>,
    quality: Arc<dyn Model>,
    embedding: Option<embedding::Embedding>,
}
impl Consolidation {
    /// Use the dedicated memory pool and exact provider assignment handles.
    pub fn new(
        pool: PgPool,
        selection: crate::memory::store::items::AuthoritySelection,
        distill: Arc<dyn Model>,
        quality: Arc<dyn Model>,
    ) -> Self {
        Self::from_store(ItemStore::new(pool, selection), distill, quality)
    }
    /// Preserve the caller's complete runtime/request authority composition.
    pub fn from_store(store: ItemStore, distill: Arc<dyn Model>, quality: Arc<dyn Model>) -> Self {
        Self {
            store,
            distill,
            quality,
            embedding: None,
        }
    }
    /// Explicit composition seam for EX-CORE-28. Missing models remain unavailable.
    pub fn register(&self, r: &mut registry::Registry) -> jobs::Result<()> {
        if !self.store.context().enabled()
            || r.context()
                .is_some_and(|root| !root.same_context(self.store.context()))
        {
            return Err(jobs::Error::Unavailable);
        }
        for (kind, reflection) in [("memory.consolidate", false), ("memory.reflect", true)] {
            r.register(
                registry::Descriptor {
                    kind,
                    capability: "remember",
                    purpose: registry::PurposeClass::Learning,
                },
                Arc::new(worker::Handler {
                    service: self.clone(),
                    reflection,
                }),
            )?;
        }
        judge::Judge {
            service: self.clone(),
        }
        .register(r)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Options {
    /// A direct session handoff stays episodic, including useful-looking prose.
    #[serde(default)]
    pub direct_handoff: bool,
    /// Documents are processed one exact, already admitted chunk at a time.
    pub document_handoff: Option<Uuid>,
    /// A correction request never gives permission to overwrite this target.
    pub supersedes: Option<Target>,
    /// EX-08: a binding-wide captured session applies to its whole binding
    /// (project or global), as Metrix capture did.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub binding_applicability: bool,
    /// EX-228: after the Writer, a second source reads each owner message
    /// on its own (Cognee's feedback detection). Its proposals go to the
    /// same Judge and decisions. One extra checkpoint; off by default.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub guidance: bool,
}
fn failure(e: jobs::Error) -> registry::Failure {
    match e {
        jobs::Error::Unavailable | jobs::Error::Backpressure => registry::Failure::Unavailable,
        // EX-228: a lock or statement timeout while reading the source or
        // offering earlier copies is retried, not a permanent loss.
        jobs::Error::Transient | jobs::Error::Lease => registry::Failure::Transient,
        _ => registry::Failure::Permanent,
    }
}
