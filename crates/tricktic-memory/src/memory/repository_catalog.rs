//! Source identities used by the indexer, repository grants and GitHub citations.
use serde::Deserialize;
use std::{collections::HashMap, sync::LazyLock};

#[derive(Deserialize)]
pub(super) struct Repository {
    pub project: String,
    pub owner: String,
    pub checkout: Option<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub embedding_group: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct Catalog {
    pub budgets_microusd: HashMap<String, i64>,
    pub repositories: Vec<Repository>,
}

pub(super) static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../scripts/ops/repo_library/repositories.json"
    ))
    .expect("valid repository catalog")
});

pub(super) fn repository(project: &str) -> Option<&'static Repository> {
    CATALOG.repositories.iter().find(|r| r.project == project)
}
