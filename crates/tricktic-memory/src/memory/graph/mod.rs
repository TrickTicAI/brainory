//! Evidence-backed graph leaf. Explicit OwnedFixture composition only.
use crate::memory::{
    domain::{self, Record},
    jobs,
    store::items::{Access, Error, ItemStore, Result},
};
use memory_protocol::{
    memory::{
        jobs::{Reference, SourceRef},
        Fence, Scope,
    },
    Uuid,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{PgPool, Postgres, Row, Transaction};
use std::collections::{BTreeMap, BTreeSet};
use time::OffsetDateTime;
mod clusters;
#[cfg(test)]
pub(in crate::memory) mod connections;
mod recall;
#[cfg(test)]
pub(in crate::memory) use recall::recall_context;
pub(in crate::memory) use recall::recall_contexts;
mod curation;
mod dispatch;
pub mod family;
mod mutation;
mod read;
mod source;
#[cfg(test)]
mod tests;
mod write;
pub use read::Query;
pub use source::CandidateSources;
pub(in crate::memory) use source::{load, load_current, Evidence};
pub use write::{EntityInput, Relation};

pub const SCHEMA: &str = "ade.memory.graph.v1";
pub const RELATIONS: &[&str] = &[
    "depends_on",
    "rejected_for",
    "supersedes",
    "blocks",
    "caused_by",
    "relates_to",
    "decision_reason",
    "resolution",
];
pub const KINDS: &[&str] = &[
    "concept",
    "project",
    "feature",
    "host",
    "resource",
    "repository",
    "service",
    "task",
    "profile",
    "skill",
    "prompt",
    "file",
    "workflow",
    "person",
    "other",
    "client",
];
#[derive(Clone)]
pub struct Graph {
    pub(in crate::memory) store: ItemStore,
}
impl Graph {
    pub fn new(pool: PgPool, selection: crate::memory::store::items::AuthoritySelection) -> Self {
        Self {
            store: ItemStore::new(pool, selection),
        }
    }
    pub fn from_store(store: ItemStore) -> Self {
        Self { store }
    }
}
fn key(text: &str) -> Result<String> {
    let mut out = String::new();
    let mut separator = false;
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            if separator && !out.is_empty() {
                out.push('-');
            }
            out.push(c.to_ascii_lowercase());
            separator = false;
        } else {
            separator = true;
        }
    }
    if out.is_empty() || out.len() > 240 {
        Err(Error::Invalid)
    } else {
        Ok(out)
    }
}
fn text(value: &str) -> Result<String> {
    let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if value.is_empty()
        || value.chars().count() > 240
        || domain::raw_secret_signal(&value).is_some()
    {
        Err(Error::Invalid)
    } else {
        Ok(value)
    }
}
