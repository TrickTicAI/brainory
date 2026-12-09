//! Shared interface only. Processing, reindex and providers own separate leaves.
use super::*;
use crate::memory::ports::Sources;
use sqlx::{Postgres, Transaction};
use std::collections::BTreeMap;

#[derive(Clone, Copy)]
pub struct Descriptor {
    pub kind: &'static str,
    pub capability: &'static str,
    pub purpose: PurposeClass,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PurposeClass {
    Learning,
    Replay,
    Setup,
    Management,
}
impl PurposeClass {
    pub fn matches(self, p: &Purpose) -> bool {
        matches!(
            (self, p),
            (Self::Learning, Purpose::Learning)
                | (Self::Replay, Purpose::Replay)
                | (Self::Setup, Purpose::Setup)
                | (Self::Management, Purpose::Management)
        )
    }
}
#[derive(Clone, Copy, Debug)]
pub enum Failure {
    Transient,
    Timeout,
    Permanent,
    Unavailable,
    ProviderOutage,
    InvalidOutput,
    Refused,
    Uncertain,
    Cancelled,
    Quota,
    /// Local admission refused before dispatch. Does not consume an attempt.
    Busy,
    Credentials,
    JudgeIsWriter,
}
pub struct Step {
    pub done: bool,
    pub result: Value,
}
#[async_trait::async_trait]
pub trait Handler: Send + Sync {
    /// Pure computation and guarded Context ports only. No detached work.
    async fn execute(&self, ctx: &Context, payload: &Value) -> std::result::Result<Step, Failure>;
    /// Write owned leaf effects using THIS transaction. Never publish externally
    /// here. Effects + checkpoint + progress commit together or all roll back.
    async fn commit(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        reference: &Reference,
        result: &Value,
    ) -> Result<()>;
    /// Bounded periodic work this handler owns, run on the worker's schedule
    /// tick. Returns how many units it advanced.
    async fn tick(&self) -> usize {
        0
    }
}
#[derive(Default)]
pub struct Registry {
    context: Option<RuntimeAuthority>,
    entries: BTreeMap<String, (Descriptor, Arc<dyn Handler>)>,
    pub(crate) sources: BTreeMap<String, Arc<dyn Sources>>,
}
impl Registry {
    pub(crate) fn for_context(context: RuntimeAuthority) -> Self {
        Self {
            context: Some(context),
            ..Self::default()
        }
    }
    pub(crate) fn context(&self) -> Option<&RuntimeAuthority> {
        self.context.as_ref()
    }
    pub fn register(&mut self, d: Descriptor, h: Arc<dyn Handler>) -> Result<()> {
        if !super::processing::KINDS.contains(&d.kind) && !super::reindex::KINDS.contains(&d.kind) {
            return Err(Error::Invalid);
        }
        if self.entries.contains_key(d.kind) {
            return Err(Error::Conflict);
        }
        self.entries.insert(d.kind.into(), (d, h));
        Ok(())
    }
    pub fn source(&mut self, family: &str, source: Arc<dyn Sources>) -> Result<()> {
        if family == "items"
            || self.sources.contains_key(family)
            || family.is_empty()
            || family.len() > 64
        {
            return Err(Error::Invalid);
        }
        self.sources.insert(family.into(), source);
        Ok(())
    }
    pub(crate) fn get(&self, kind: &str) -> Result<&(Descriptor, Arc<dyn Handler>)> {
        self.entries.get(kind).ok_or(Error::Unavailable)
    }
    pub(crate) async fn tick(&self) -> usize {
        let mut advanced = 0;
        for (_, handler) in self.entries.values() {
            advanced += handler.tick().await;
        }
        advanced
    }
    pub fn available(&self) -> Vec<&str> {
        self.entries.keys().map(String::as_str).collect()
    }
}
