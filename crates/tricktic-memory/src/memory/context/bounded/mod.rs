//! Default-off, finite server-side recall. The model selects operations, never executes tools.
use super::*;
use crate::memory::{
    ports::{Model, Permit},
    providers::{generation, registry::Providers},
};
use memory_protocol::memory::{
    jobs::{Purpose, Reference},
    providers::generation::{Mode as GenerationMode, Request},
    retrieval::{Budget, Recall},
};
use std::{collections::BTreeMap, time::Duration};
mod activation;
mod run;
pub(in crate::memory::context) mod state;
mod tools;

#[derive(Clone)]
pub struct Worker {
    providers: Option<Providers>,
    bindings: Option<std::collections::BTreeSet<Uuid>>,
    #[cfg(test)]
    model: Option<Arc<dyn Model>>,
}
impl Worker {
    pub fn configured(providers: Providers) -> Self {
        Self {
            providers: Some(providers),
            bindings: Some(activation::bindings(
                std::env::var("TRICKTIC_MEMORY_BOUNDED_RECALL_BINDINGS")
                    .ok()
                    .as_deref(),
            )),
            #[cfg(test)]
            model: None,
        }
    }
    #[cfg(test)]
    pub(in crate::memory::context) fn fixture(model: Arc<dyn Model>) -> Self {
        Self {
            providers: None,
            bindings: None,
            model: Some(model),
        }
    }
    #[cfg(test)]
    pub(in crate::memory::context) fn restrict_bindings(&mut self, value: Option<&str>) {
        self.bindings = Some(activation::bindings(value));
    }
    async fn model(&self, s: &Scope, f: &Fence) -> Result<Arc<dyn Model>> {
        #[cfg(test)]
        if let Some(model) = &self.model {
            return Ok(model.clone());
        }
        self.providers
            .as_ref()
            .ok_or(Error::Unavailable)?
            .bind_generation(s, f, GenerationMode::BoundedRecall)
            .await
            .map_err(|_| Error::Unavailable)
    }
}
/// Researcher ceiling (EX-158). The shortest recovery is two sequential model
/// calls: about 2.5 s each for Claude Sonnet at low effort, but 7-9 s each for
/// the Codex fallback, so 20 s lets either selected Writer finish.
pub(super) const RESEARCH_SECS: u64 = 20;
#[derive(Default)]
pub(super) struct Contribution {
    pub candidates: Vec<TaskContextExperientialCandidate>,
    pub sources: Vec<SourceRef>,
    pub attempt: Option<Uuid>,
    pub status: String,
    pub model_calls: i32,
    pub searches: i32,
    pub failure: Option<String>,
    pub search_reports: Vec<Value>,
    /// Each researcher search's (selection, committed) source revisions, in
    /// order. Its own repeat-recall feedback advances the binding snapshot;
    /// composition accepts exactly this chain and nothing else (EX-158).
    pub revisions: Vec<(Option<i64>, Option<i64>)>,
}
#[derive(Default)]
struct Counts {
    calls: i32,
    searches: i32,
    hops: u8,
    bytes: usize,
    failure: Option<String>,
    search_reports: Vec<Value>,
    revisions: Vec<(Option<i64>, Option<i64>)>,
    // Content-free stage marker for deadline diagnosis: which step was in
    // flight and how long after researcher start it began.
    started: Option<tokio::time::Instant>,
    stage: &'static str,
    stage_ms: u128,
}
impl Counts {
    fn enter(&mut self, stage: &'static str) {
        self.stage = stage;
        self.stage_ms = self.started.map_or(0, |t| t.elapsed().as_millis());
    }
    fn deadline(&self) -> String {
        format!(
            "researcher_deadline stage={} stage_started_ms={}",
            self.stage, self.stage_ms
        )
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Action {
    action: String,
    query: String,
    id: String,
    relation: String,
    ids: Vec<String>,
}

impl Context {
    pub(super) async fn bounded_contribution(
        &self,
        s: &Scope,
        f: &Fence,
        q: &ComposeRequest,
        query: &str,
        direct: &Value,
        allowance: Option<Duration>,
    ) -> Result<Contribution> {
        let Some(b) = &q.bounded_recall else {
            return Ok(Contribution::default());
        };
        let Some(worker) = &self.bounded else {
            return Ok(Contribution {
                status: "disabled".into(),
                ..Default::default()
            });
        };
        // The global worker switch never authorizes ordinary/private scopes.
        // This additional ceiling cannot grant provider, source or recall access.
        if worker
            .bindings
            .as_ref()
            .is_some_and(|ids| !ids.contains(&s.binding_id))
        {
            return Ok(Contribution {
                status: "disabled_scope".into(),
                ..Default::default()
            });
        }
        let mut a = self.gate(s, f).await?;
        let Some(attempt) = state::claim(&mut a, q).await? else {
            return Ok(Contribution {
                status: "deduplicated".into(),
                ..Default::default()
            });
        };
        a.commit().await?;
        let mut counts = Counts::default();
        let eligible = matches!(
            b.trigger,
            RecallTrigger::TaskStart | RecallTrigger::TaskChange
        ) && q.source_id.is_some()
            && q.observation_id.is_some()
            && !q.include_historical_workspaces
            && q.as_of.is_none()
            && !f.paused
            && query.trim().len() >= 4
            && !tools::unsafe_text(query)
            && (b.contradictory
                || direct["items"]
                    .as_array()
                    .is_some_and(|v| v.iter().filter(|v| v.get("standing").is_none()).count() < 2));
        let result = if eligible {
            counts.started = Some(tokio::time::Instant::now());
            counts.enter("model_selection");
            // One deadline includes model admission, search, graph reads and final validation.
            let outcome = tokio::time::timeout(
                allowance
                    .unwrap_or(Duration::from_secs(RESEARCH_SECS))
                    .min(Duration::from_secs(RESEARCH_SECS)),
                Box::pin(self.bounded_run(worker, s, f, q, query, direct, &mut counts)),
            )
            .await;
            outcome.unwrap_or_else(|_| {
                // The dropped run cannot report; classify the outer deadline here.
                counts.failure = Some(counts.deadline());
                Err(Error::Unavailable)
            })
        } else {
            Ok(Contribution {
                status: "ineligible".into(),
                ..Default::default()
            })
        };
        let mut contribution = result.unwrap_or_else(|_| Contribution {
            status: "fallback".into(),
            ..Default::default()
        });
        contribution.attempt = Some(attempt);
        contribution.model_calls = counts.calls;
        contribution.searches = counts.searches;
        contribution.failure = counts.failure;
        contribution.search_reports = counts.search_reports;
        contribution.revisions = counts.revisions;
        // This terminal receipt is content-free. A dropped request remains 'interrupted'
        // and is also deduplicated; it is never silently retried after restart.
        sqlx::query(
            "UPDATE memory_bounded_attempts SET state=$2,model_calls=$3,searches=$4 WHERE id=$1",
        )
        .bind(attempt)
        .bind(&contribution.status)
        .bind(counts.calls)
        .bind(counts.searches)
        .execute(self.store.context().pool())
        .await?;
        Ok(contribution)
    }
}
