//! Deterministic, commit-derived reference-memory indexers (ADR-071).
//!
//! This module deliberately accepts source bytes rather than touching the file
//! system. The worker owns Git and database I/O; this crate owns reproducible
//! parsing, stable identities, and structural edges. Reference rows never enter
//! the experiential `memory_items` lifecycle.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub const REFERENCE_INDEX_SCHEMA_VERSION: u16 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceIndexKind {
    Repository,
    Api,
    Database,
    Contracts,
    Decisions,
    Board,
    History,
}

impl ReferenceIndexKind {
    pub const ALL: [Self; 7] = [
        Self::Repository,
        Self::Api,
        Self::Database,
        Self::Contracts,
        Self::Decisions,
        Self::Board,
        Self::History,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Repository => "repository",
            Self::Api => "api",
            Self::Database => "database",
            Self::Contracts => "contracts",
            Self::Decisions => "decisions",
            Self::Board => "board",
            Self::History => "history",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceIndexStatus {
    Complete,
    Partial,
    Unavailable,
}

impl ReferenceIndexStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Partial => "partial",
            Self::Unavailable => "unavailable",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceSourceKind {
    Module,
    ApiRoute,
    DatabaseTable,
    DatabaseColumn,
    DatabaseForeignKey,
    Contract,
    ContractSymbol,
    Decision,
    Document,
    BoardUnit,
    PullRequest,
    Run,
}

impl ReferenceSourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Module => "module",
            Self::ApiRoute => "api_route",
            Self::DatabaseTable => "database_table",
            Self::DatabaseColumn => "database_column",
            Self::DatabaseForeignKey => "database_foreign_key",
            Self::Contract => "contract",
            Self::ContractSymbol => "contract_symbol",
            Self::Decision => "decision",
            Self::Document => "document",
            Self::BoardUnit => "board_unit",
            Self::PullRequest => "pull_request",
            Self::Run => "run",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReferenceAnchor {
    pub path: String,
    pub line_start: u32,
    pub line_end: u32,
}

impl ReferenceAnchor {
    pub fn new(path: impl Into<String>, line_start: usize, line_end: usize) -> Self {
        Self {
            path: normalize_path(&path.into()),
            line_start: line_start.max(1) as u32,
            line_end: line_end.max(line_start).max(1) as u32,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReferenceRow {
    pub id: String,
    pub index_kind: ReferenceIndexKind,
    pub source_kind: ReferenceSourceKind,
    pub source_ref: String,
    pub source_revision: String,
    pub derived_from_commit: String,
    pub anchor: ReferenceAnchor,
    pub title: String,
    pub summary: String,
    /// `deterministic_source` today; any future model summary must use a
    /// distinct provenance value and pass the eval gate required by ADR-071.
    pub summary_provenance: String,
    #[serde(default)]
    pub metadata: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReferenceEdge {
    pub id: String,
    pub index_kind: ReferenceIndexKind,
    pub edge_kind: String,
    pub from_ref: String,
    pub to_ref: String,
    pub derived_from_commit: String,
    pub anchor: ReferenceAnchor,
    #[serde(default)]
    pub metadata: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReferenceIndexSection {
    pub kind: ReferenceIndexKind,
    pub status: ReferenceIndexStatus,
    pub error: Option<String>,
    pub rows: Vec<ReferenceRow>,
    pub edges: Vec<ReferenceEdge>,
}

impl ReferenceIndexSection {
    fn complete(
        kind: ReferenceIndexKind,
        mut rows: Vec<ReferenceRow>,
        mut edges: Vec<ReferenceEdge>,
    ) -> Self {
        sort_rows_and_edges(&mut rows, &mut edges);
        Self {
            kind,
            status: ReferenceIndexStatus::Complete,
            error: None,
            rows,
            edges,
        }
    }

    fn unavailable(kind: ReferenceIndexKind, error: impl Into<String>) -> Self {
        Self {
            kind,
            status: ReferenceIndexStatus::Unavailable,
            error: Some(error.into()),
            rows: Vec::new(),
            edges: Vec::new(),
        }
    }

    pub fn mark_partial(mut self, error: impl Into<String>) -> Self {
        self.status = ReferenceIndexStatus::Partial;
        self.error = Some(error.into());
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReferenceIndexBatch {
    pub schema_version: u16,
    pub derived_from_commit: String,
    pub sections: Vec<ReferenceIndexSection>,
}

impl ReferenceIndexBatch {
    pub fn rows(&self) -> impl Iterator<Item = &ReferenceRow> {
        self.sections.iter().flat_map(|section| section.rows.iter())
    }

    pub fn edges(&self) -> impl Iterator<Item = &ReferenceEdge> {
        self.sections
            .iter()
            .flat_map(|section| section.edges.iter())
    }

    pub fn status(&self) -> ReferenceIndexStatus {
        if self
            .sections
            .iter()
            .all(|section| section.status == ReferenceIndexStatus::Complete)
        {
            ReferenceIndexStatus::Complete
        } else if self
            .sections
            .iter()
            .all(|section| section.status == ReferenceIndexStatus::Unavailable)
        {
            ReferenceIndexStatus::Unavailable
        } else {
            ReferenceIndexStatus::Partial
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReferenceSourceFile {
    pub path: String,
    pub content: String,
}

impl ReferenceSourceFile {
    pub fn new(path: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            path: normalize_path(&path.into()),
            content: content.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoardReferenceRecord {
    pub unit_id: String,
    pub title: String,
    pub status: String,
    pub owned_paths: Vec<String>,
    pub forbidden_paths: Vec<String>,
    pub depends_on: Vec<String>,
    pub history: Vec<String>,
    pub source_revision: String,
    pub anchor: ReferenceAnchor,
    #[serde(default)]
    pub metadata: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryReferenceRecord {
    pub source_kind: ReferenceSourceKind,
    pub source_ref: String,
    pub source_revision: String,
    pub title: String,
    pub summary: String,
    pub touched_paths: Vec<String>,
    pub anchor: ReferenceAnchor,
    #[serde(default)]
    pub metadata: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceIndexError(String);

impl std::fmt::Display for ReferenceIndexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ReferenceIndexError {}

type IndexResult = Result<(Vec<ReferenceRow>, Vec<ReferenceEdge>), ReferenceIndexError>;

pub fn build_reference_batch(
    derived_from_commit: &str,
    files: &[ReferenceSourceFile],
    board_records: &[BoardReferenceRecord],
    history_records: &[HistoryReferenceRecord],
) -> Result<ReferenceIndexBatch, ReferenceIndexError> {
    validate_commit(derived_from_commit)?;

    let board = section(ReferenceIndexKind::Board, || {
        index_board_records(derived_from_commit, files, board_records)
    });
    let parsed_boards = board
        .rows
        .iter()
        .filter(|row| row.source_kind == ReferenceSourceKind::BoardUnit)
        .filter_map(board_record_from_row)
        .collect::<Vec<_>>();
    let repository = section(ReferenceIndexKind::Repository, || {
        index_repository_modules(derived_from_commit, files, &parsed_boards)
    });
    let api = section(ReferenceIndexKind::Api, || {
        index_api_routes(derived_from_commit, files)
    });
    let database = section(ReferenceIndexKind::Database, || {
        index_database_schema(derived_from_commit, files)
    });
    let contracts = section(ReferenceIndexKind::Contracts, || {
        index_contracts(derived_from_commit, files)
    });
    let decisions = section(ReferenceIndexKind::Decisions, || {
        index_decisions(derived_from_commit, files)
    });
    let history = section(ReferenceIndexKind::History, || {
        index_history_records(derived_from_commit, history_records)
    });

    Ok(ReferenceIndexBatch {
        schema_version: REFERENCE_INDEX_SCHEMA_VERSION,
        derived_from_commit: derived_from_commit.to_string(),
        sections: vec![
            repository, api, database, contracts, decisions, board, history,
        ],
    })
}

fn section(kind: ReferenceIndexKind, build: impl FnOnce() -> IndexResult) -> ReferenceIndexSection {
    match build() {
        Ok((rows, edges)) => ReferenceIndexSection::complete(kind, rows, edges),
        Err(error) => ReferenceIndexSection::unavailable(kind, error.to_string()),
    }
}

mod repository;
use repository::*;
mod api;
pub use api::openapi_operations;
use api::*;
mod schema;
use schema::*;
mod sql;
use sql::*;
mod alter;
use alter::*;
mod contracts;
use contracts::*;
mod documents;
use documents::*;
pub fn parse_board(file: &ReferenceSourceFile, commit: &str) -> Option<BoardReferenceRecord> {
    documents::board_record_from_markdown(file, commit)
}
mod helpers;
use helpers::*;
#[cfg(test)]
mod tests;
