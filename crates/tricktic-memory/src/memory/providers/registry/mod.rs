//! Scoped provider management and durable admission, isolated from activation.
use super::credentials::Custody;
use crate::memory::runtime_authority::RuntimeAuthority;
use crate::memory::store::items::{Access, AuthoritySelection, ItemStore};
use memory_protocol::{
    memory::{providers::*, Fence, Scope},
    Uuid,
};
use serde_json::{json, Value};
use sqlx::{PgPool, Row};
use std::{collections::BTreeMap, sync::Arc};
mod account;
pub mod adapters;
mod assignments;
mod background;
mod backup;
mod budget;
pub(in crate::memory) use budget::admission_lock;
pub(super) use budget::{refusal, serialize};
mod choices;
pub mod defaults;
pub mod family;
mod http;
mod independence;
mod policy;
mod query;
mod query_cache;
mod runtime;
#[cfg(test)]
pub(super) use runtime::capacity_pause;
mod settings;
mod slots;
pub mod tape;
#[cfg(test)]
mod tests;
pub mod throwaway;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("Choose a different model for Judge and Writer. A model cannot judge its own work.")]
    JudgeIsWriter,
    #[error("Memory model configuration is unavailable.")]
    Unavailable,
    #[error("The background provider is temporarily unavailable; work is retained.")]
    BackgroundUnavailable,
    #[error("The model or credential is unavailable in this scope.")]
    NotFound,
    #[error("Current memory policy does not allow this operation.")]
    Denied,
    #[error("Settings changed. Refresh and review the current version.")]
    Conflict,
    #[error("The model request or configuration is invalid.")]
    Invalid,
    #[error("Memory usage has reached its configured limit.")]
    Quota,
    #[error("Memory model calls are busy. This request was not sent; try again shortly.")]
    Busy,
    #[error("The provider did not respond in time. Its cost may be unknown.")]
    Timeout,
    #[error("This call may already have been sent. Review its usage receipt.")]
    Unknown,
    #[error("The memory model call was cancelled.")]
    Cancelled,
    #[error(
        "The provider returned an incompatible response. Review the model revision or adapter."
    )]
    Response,
    #[error("The model declined this memory processing request. No judgment was recorded.")]
    Refused,
    #[error("No model in this project uses this provider, so the new key cannot be tested here. Replace it from a project that uses the provider.")]
    Untestable,
    #[error(
        "Test this choice first. Applying needs a passing test from the last fifteen minutes."
    )]
    TestRequired,
}
pub type Result<T> = std::result::Result<T, Error>;
impl From<sqlx::Error> for Error {
    fn from(_: sqlx::Error) -> Self {
        Self::Unavailable
    }
}
impl From<serde_json::Error> for Error {
    fn from(_: serde_json::Error) -> Self {
        Self::Invalid
    }
}
impl From<crate::memory::store::items::Error> for Error {
    fn from(e: crate::memory::store::items::Error) -> Self {
        use crate::memory::store::items::Error as E;
        match e {
            E::Denied => Self::Denied,
            E::NotFound => Self::NotFound,
            E::Conflict => Self::Conflict,
            E::Invalid => Self::Invalid,
            _ => Self::Unavailable,
        }
    }
}
#[derive(Clone)]
pub struct Providers {
    pub(in crate::memory::providers) repository_batches: bool,
    query_cache: Arc<std::sync::Mutex<query_cache::QueryCache>>,
    slots: slots::Slots,
    context: RuntimeAuthority,
    pub(in crate::memory::providers) enabled: bool,
    pub(in crate::memory::providers) pool: PgPool,
    pub(in crate::memory::providers) store: ItemStore,
    custody: Arc<Custody>,
    pub(in crate::memory::providers) adapters: Arc<BTreeMap<String, Arc<dyn adapters::Adapter>>>,
    pub(in crate::memory::providers) generation_sources:
        Arc<BTreeMap<String, Arc<dyn crate::memory::ports::Sources>>>,
    pub(in crate::memory::providers) generation_workers: Vec<String>,
    /// Provider-reported lists and prices, when the composition fetches them.
    pub(in crate::memory::providers) catalog: Option<super::catalog::Book>,
    /// Search and Ranking accept only models this release was calibrated for.
    pub(in crate::memory::providers) shipped_search: bool,
    /// The Codex login flow, when the Codex adapter is installed (EX-33).
    managed: Option<(super::managed::Manager, bool, bool)>,
    pub(in crate::memory::providers) codex:
        Option<crate::memory::providers::generation::CodexSubscription>,
    /// The Claude sign-in, when the Claude subscription is offered (EX-71).
    pub(in crate::memory::providers) claude_login:
        Option<crate::memory::providers::generation::ClaudeLogin>,
    /// EX-187: recorded provider answers (disposable test database only).
    pub(in crate::memory::providers) tape: Option<Arc<tape::Tape>>,
}
impl Providers {
    /// Explicit isolated composition only. No env-selected provider or fallback.
    pub fn new(
        pool: PgPool,
        selection: AuthoritySelection,
        custody: Arc<Custody>,
        adapters: BTreeMap<String, Arc<dyn adapters::Adapter>>,
    ) -> Self {
        Self::with_context(
            RuntimeAuthority::selected(pool, selection),
            custody,
            adapters,
        )
    }
    pub fn with_context(
        context: RuntimeAuthority,
        custody: Arc<Custody>,
        adapters: BTreeMap<String, Arc<dyn adapters::Adapter>>,
    ) -> Self {
        Self {
            repository_batches: false,
            query_cache: Arc::new(std::sync::Mutex::new(query_cache::QueryCache::default())),
            slots: slots::Slots::default(),
            enabled: context.enabled(),
            store: context.store(),
            pool: context.pool().clone(),
            context,
            custody,
            adapters: Arc::new(adapters),
            generation_sources: Arc::new(BTreeMap::new()),
            generation_workers: vec![],
            catalog: None,
            shipped_search: false,
            codex: None,
            claude_login: None,
            managed: None,
            tape: tape::configured(),
        }
    }
    /// EX-187: answer embedding and rerank calls from this recording.
    #[cfg(test)]
    pub(in crate::memory) fn with_tape(mut self, tape: Arc<tape::Tape>) -> Self {
        self.tape = Some(tape);
        self
    }
    pub fn with_managed_clis(
        mut self,
        manager: super::managed::Manager,
        codex: bool,
        claude: bool,
    ) -> Self {
        self.managed = Some((manager, codex, claude));
        self
    }
    /// EX-63: the same custody seals the offsite backup app password.
    pub(crate) fn custody(&self) -> Arc<Custody> {
        self.custody.clone()
    }
    /// The lists the installed adapters read their live models and prices from.
    pub fn with_catalog(mut self, book: super::catalog::Book) -> Self {
        self.catalog = Some(book);
        self
    }
    /// Release composition: an uncalibrated Search or Ranking model cannot be
    /// selected (EX-32). Isolated fixtures leave this off.
    pub fn with_shipped_search(mut self) -> Self {
        self.shipped_search = true;
        self
    }
    /// Loads provider lists on first use and keeps them current. `wait` is for
    /// callers that cannot proceed without a listed model; recall never waits.
    pub(in crate::memory::providers) async fn listings(&self, wait: bool) {
        if let Some(book) = &self.catalog {
            book.ready(wait).await;
        }
    }
    pub(crate) fn context(&self) -> &RuntimeAuthority {
        &self.context
    }
    pub(crate) fn without_authority(mut self) -> Self {
        self.context = RuntimeAuthority::unavailable(self.pool.clone());
        self.store = self.context.store();
        self.enabled = false;
        self
    }
    pub(in crate::memory::providers) async fn management(
        &self,
        scope: &Scope,
        fence: &Fence,
        write: bool,
    ) -> Result<Access> {
        self.listings(true).await;
        Ok(self
            .store
            .access(scope, fence, "memory.manage_models", write)
            .await?)
    }
}
fn capability(s: Surface) -> Capability {
    match s {
        Surface::Embedding => Capability::Embedding,
        Surface::Rerank | Surface::LearnedRerank => Capability::Rerank,
        _ => Capability::StructuredGeneration,
    }
}
fn default_assignment(s: Surface) -> Assignment {
    match s {
        Surface::Embedding | Surface::Rerank | Surface::QueryExpansion => Assignment::Deterministic,
        _ => Assignment::Unconfigured,
    }
}
