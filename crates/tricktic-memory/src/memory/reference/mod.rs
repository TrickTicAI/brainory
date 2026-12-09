//! Commit-derived D5 references. No promotion, decay, feedback or model egress.
use crate::memory::{
    jobs,
    store::items::{Error, ItemStore, Result},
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
mod admission;
pub mod checkouts;
mod dispatch;
pub mod family;
pub mod git;
mod legacy;
pub mod parser;
mod store;
pub(crate) use admission::admit;
pub use admission::ReferenceSources;
#[cfg(test)]
mod tests;

pub const SCHEMA: &str = "ade.memory.reference.v1";
#[derive(Clone)]
pub struct References {
    pub(crate) store: ItemStore,
}
impl References {
    pub fn new(pool: PgPool, selection: crate::memory::store::items::AuthoritySelection) -> Self {
        Self {
            store: ItemStore::new(pool, selection),
        }
    }
    pub fn from_store(store: ItemStore) -> Self {
        Self { store }
    }
}
/// Configured adapter identity. Checkout location is private server-held config.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub repository_id: Uuid,
    pub repository: String,
    pub main_ref: String,
    pub board_ref: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Commits {
    pub main: String,
    pub board: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub identity: Identity,
    pub commits: Commits,
    pub batch: parser::ReferenceIndexBatch,
    pub coverage: Vec<String>,
}
pub fn valid_path(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 1024
        && !v.starts_with('/')
        && !v.contains(['\\', ':', '\0'])
        && v.split('/').all(|p| !p.is_empty() && p != "." && p != "..")
        && v.bytes().all(|b| !b.is_ascii_control())
}
pub fn valid_commit(v: &str) -> bool {
    matches!(v.len(), 40 | 64)
        && v.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
impl Identity {
    pub fn validate(&self) -> Result<()> {
        let safe = |s: &str| {
            !s.is_empty()
                && s.len() <= 240
                && !s.starts_with(['-', '.', '/'])
                && !s.ends_with('/')
                && !s.contains("//")
                && !s.contains("..")
                && !s.contains("@{")
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"/-_.".contains(&b))
        };
        if self.repository_id.is_nil()
            || !safe(&self.repository)
            || !safe(&self.main_ref)
            || !safe(&self.board_ref)
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}
impl Snapshot {
    pub fn validate(&self) -> Result<()> {
        self.identity.validate()?;
        if !valid_commit(&self.commits.main)
            || self
                .commits
                .board
                .as_deref()
                .is_some_and(|c| !valid_commit(c))
            || self.batch.derived_from_commit != self.commits.main
            || self.batch.schema_version != 1
            || self.batch.sections.len() != 7
            || self.batch.rows().count() > 100_000
            || self.batch.edges().count() > 100_000
        {
            return Err(Error::Invalid);
        }
        let mut kinds = std::collections::BTreeSet::new();
        for section in &self.batch.sections {
            if !kinds.insert(section.kind) {
                return Err(Error::Invalid);
            }
            for row in &section.rows {
                if row.index_kind != section.kind
                    || row.derived_from_commit != self.commits.main
                    || !valid_path(&row.anchor.path)
                    || row.anchor.line_start == 0
                    || row.anchor.line_end < row.anchor.line_start
                    || row.summary_provenance != "deterministic_source"
                    || (section.kind == parser::ReferenceIndexKind::Board
                        && self.commits.board.as_ref() != Some(&row.source_revision))
                {
                    return Err(Error::Invalid);
                }
                if crate::memory::domain::raw_secret_signal(&serde_json::to_string(row)?).is_some()
                {
                    return Err(Error::Denied);
                }
            }
            for edge in &section.edges {
                if edge.index_kind != section.kind
                    || edge.derived_from_commit != self.commits.main
                    || !valid_path(&edge.anchor.path)
                    || crate::memory::domain::raw_secret_signal(&serde_json::to_string(edge)?)
                        .is_some()
                {
                    return Err(Error::Invalid);
                }
            }
        }
        Ok(())
    }
}
