//! EX-185 (d): at a task start, a small model chooses the memories the task
//! needs from the reranker's best candidates, instead of the fixed score
//! floor.
//!
//! On the memory benchmark the needed memories of failing task starts score
//! 0.42 to 0.51 at the reranker while the best memory of an unrelated task
//! scores 0.56 to 0.66, so no floor delivers one without the other. The
//! chooser is off until the owner turns it on (`memory_task_start_chooser_settings`
//! on the account's global memory). It runs on a project task start whose
//! reranker scored its candidates. It is offered only candidates that every
//! other check passed (scope, trust, supersession, project isolation) and that
//! the floor alone rejected or kept, and it may pick at most `MAX_ITEMS`.
//!
//! The call is the Writer's `task_start_choice` mode: recall-only admission, the
//! reranker's source and erasure checks, a usage receipt, and the lookup's own
//! deadline. Every record is rehydrated from current authorized sources. When
//! the model is not configured, fails, asks for more, or does not answer
//! before the deadline, the task start keeps the floor's result.
use super::*;
use crate::memory::jobs::registry::Failure;
use crate::memory::ports::Permit;
use crate::memory::providers::{generation, rerank::source};
use memory_protocol::memory::{
    jobs::{Purpose as JobPurpose, Reference},
    providers::{
        generation::{Mode as GenerationMode, Request as GenerationRequest},
        rerank::Selection,
    },
};
use memory_protocol::Uuid;
use tokio::time::Instant;

pub const RULE: &str = "reranked-model-choice/v1";
/// Candidates the model sees, best reranker score first.
pub const OFFERED: usize = 10;
/// Time a task-start lookup gains while the chooser is on: the Claude CLI
/// answers in 3 to 4 seconds.
/// The client waits 4 seconds longer for a project task start to match.
pub const EXTRA_MS: u64 = 3500;
/// Absolute cutoff measured from lookup start, leaving time to re-admit and deliver.
pub(in crate::memory) const fn call_cutoff_ms(extra_ms: u64) -> u64 {
    TASK_START_MS + extra_ms - DELIVERY_MS - 100
}
/// A call that would have less time than this is not started.
pub(crate) const MIN_CALL_MS: u64 = 1500;
const RECORD_CHARS: usize = 900;

/// The owner's setting for this project's account.
pub(super) async fn enabled(a: &mut Access) -> Result<bool> {
    if a.scope.scope_type != "project" {
        return Ok(false);
    }
    Ok(sqlx::query_scalar(
        "SELECT coalesce(bool_or(c.enabled),false) FROM memory_facade_bindings p \
         JOIN memory_facade_bindings g ON g.account_id=p.account_id \
         JOIN memory_task_start_chooser_settings c ON c.binding_id=g.id WHERE p.id=$1",
    )
    .bind(a.scope.binding_id)
    .fetch_one(&mut *a.tx)
    .await?)
}

#[cfg(test)]
tokio::task_local! {
    /// Tests: the model's answer, instead of a model. `Null` is a failed call.
    pub(crate) static TEST_ANSWER: Value;
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Choice {
    /// The model picked these ids, best reranker score first.
    Chosen(Vec<String>),
    /// The model found none that applies: the task start delivers no task memory.
    Abstained,
    /// No usable answer: the task start keeps the floor's result.
    Fallback {
        reason: &'static str,
        /// Matches the provider usage row if this attempt reached reservation.
        effect_id: Option<Uuid>,
    },
}
impl Choice {
    fn fallback(reason: &'static str) -> Self {
        Self::Fallback {
            reason,
            effect_id: None,
        }
    }

    pub(super) fn state(&self) -> &'static str {
        match self {
            Self::Chosen(_) => "chosen",
            Self::Abstained => "abstained",
            Self::Fallback { .. } => "fallback",
        }
    }
}

/// Receipt labels for a failed dispatch. The provider usage row retains
/// the adapter's narrower diagnosis when it received a terminal result.
fn failure_reason(error: Failure) -> &'static str {
    match error {
        Failure::InvalidOutput => "invalid_output",
        Failure::Refused => "model_refused",
        Failure::Timeout => "provider_timeout",
        Failure::Uncertain => "transport_uncertain",
        Failure::Unavailable | Failure::ProviderOutage => "provider_unavailable",
        Failure::Cancelled => "authorization_or_configuration",
        Failure::Quota => "quota",
        Failure::Busy => "busy",
        Failure::Credentials => "credentials",
        Failure::Permanent => "request_rejected",
        Failure::Transient => "transient",
        Failure::JudgeIsWriter => "assignment_conflict",
    }
}

/// The model's answer as a choice among `offered` (ids in reranker order).
pub(super) fn parse(output: &Value, offered: &[String]) -> Choice {
    let Some(named) = output["use"].as_array() else {
        return Choice::fallback("invalid_output");
    };
    let named: std::collections::HashSet<&str> = named.iter().filter_map(Value::as_str).collect();
    let chosen: Vec<String> = offered
        .iter()
        .filter(|id| named.contains(id.as_str()))
        .take(automatic::MAX_ITEMS)
        .cloned()
        .collect();
    if chosen.is_empty() {
        Choice::Abstained
    } else {
        Choice::Chosen(chosen)
    }
}

impl Retrieval {
    /// `EXTRA_MS` when the owner's chooser is on for this project, else 0.
    pub(crate) async fn chooser_extra(&self, scope: &Scope, fence: &Fence) -> u64 {
        let Ok(mut a) = self.gate(scope, fence).await else {
            return 0;
        };
        let on = enabled(&mut a).await.unwrap_or(false);
        let _ = a.commit().await;
        if on {
            EXTRA_MS
        } else {
            0
        }
    }
    /// Ask the model which of `offered` (best first) this task start needs.
    pub(super) async fn choose(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: &Recall,
        offered: &[(String, i64)],
        cloud_allowed: bool,
        deadline: Instant,
    ) -> Choice {
        if offered.is_empty() {
            return Choice::Abstained;
        }
        if deadline.saturating_duration_since(Instant::now()) < Duration::from_millis(MIN_CALL_MS) {
            return Choice::fallback("no_time");
        }
        #[cfg(test)]
        let answer = TEST_ANSWER.try_with(Clone::clone).ok();
        #[cfg(not(test))]
        let answer: Option<Value> = None;
        let model = if answer.is_some() {
            None
        } else {
            let Some(providers) = self.provider.as_ref().and_then(|p| p.scoped_embeddings()) else {
                return Choice::fallback("no_model");
            };
            let model = match tokio::time::timeout_at(
                deadline,
                providers.bind_generation(scope, fence, GenerationMode::TaskStartChoice),
            )
            .await
            {
                Ok(Ok(model)) => model,
                Ok(Err(_)) => return Choice::fallback("no_model"),
                Err(_) => return Choice::fallback("timeout"),
            };
            if model.cloud() && !cloud_allowed {
                return Choice::fallback("cloud_not_allowed");
            }
            Some(model)
        };
        let selection = Selection {
            workspace_id: q.workspace_id,
            observation_id: q.observation_id,
        };
        let Ok(mut a) = self.store.access(scope, fence, "recall", false).await else {
            return Choice::fallback("access");
        };
        let mut records = Vec::new();
        let mut sources = Vec::new();
        let mut ids = Vec::new();
        for (id, revision) in offered.iter().take(OFFERED) {
            let Ok((r, refs)) = source::hydrate(&mut a, id, &selection).await else {
                continue;
            };
            if r.revision != *revision {
                continue;
            }
            records.push(json!({"id":r.id,"revision":r.revision,
                "content":source::text(&r).chars().take(RECORD_CHARS).collect::<String>(),
                "authority":r.source_authority,"confidence":r.confidence}));
            sources.extend(refs);
            ids.push(r.id.clone());
        }
        if a.commit().await.is_err() {
            return Choice::fallback("access");
        }
        if ids.is_empty() {
            return Choice::Abstained;
        }
        let task: String = q.query.chars().take(4000).collect();
        let input = json!(GenerationRequest::new(
            GenerationMode::TaskStartChoice,
            json!({"task":task,"records":records})
        ));
        if let Err(reason) = generation::check_chooser_input(&input) {
            return Choice::fallback(reason);
        }
        let reference = Reference {
            scope: scope.clone(),
            fence: fence.clone(),
            purpose: JobPurpose::Recall,
            egress_revision: 0,
            workspace_id: q.workspace_id,
            observation_id: q.observation_id,
            sources,
        };
        let permit = Permit {
            reference: &reference,
            effect_id: Uuid::new_v4(),
            internal: true,
        };
        let Some(model) = model else {
            return match answer {
                Some(Value::Null) | None => Choice::fallback(failure_reason(Failure::Unavailable)),
                Some(output) => parse(&output, &ids),
            };
        };
        let surface = GenerationMode::TaskStartChoice.surface();
        let reason =
            match tokio::time::timeout_at(deadline, model.call(&permit, surface.key(), &input))
                .await
            {
                Ok(Ok(value)) => return parse(&value["output"], &ids),
                Ok(Err(error)) => failure_reason(error),
                Err(_) => "timeout",
            };
        Choice::Fallback {
            reason,
            effect_id: Some(permit.effect_id),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chooser_fallback_identifies_the_failed_stage() {
        for (error, reason) in [
            (Failure::InvalidOutput, "invalid_output"),
            (Failure::Refused, "model_refused"),
            (Failure::Timeout, "provider_timeout"),
            (Failure::Uncertain, "transport_uncertain"),
            (Failure::Cancelled, "authorization_or_configuration"),
        ] {
            assert_eq!(failure_reason(error), reason);
        }

        let mut input = generation::synthetic(GenerationMode::TaskStartChoice);
        assert_eq!(generation::check_chooser_input(&input), Ok(()));
        input["evidence"]["records"][0]["content"] = json!(format!("sk-{}", "x".repeat(20)));
        assert_eq!(
            generation::check_chooser_input(&input),
            Err("egress_secret_check")
        );
        input["evidence"]["records"] = json!([]);
        input["evidence"]["task"] = json!("");
        assert_eq!(
            generation::check_chooser_input(&input),
            Err("invalid_input")
        );
    }

    #[test]
    fn mem185_the_answer_picks_offered_ids_in_reranker_order() {
        let offered: Vec<String> = ["a", "b", "c", "d"].map(String::from).to_vec();
        let pick = |ids: &[&str]| json!({ "use": ids });
        assert_eq!(
            parse(&pick(&["c", "a"]), &offered),
            Choice::Chosen(vec!["a".into(), "c".into()])
        );
        assert_eq!(
            parse(&pick(&["d", "c", "b", "a"]), &offered),
            Choice::Chosen(vec!["a".into(), "b".into(), "c".into()]),
            "at most three"
        );
        assert_eq!(
            parse(&pick(&["invented"]), &offered),
            Choice::Abstained,
            "an id that was not offered is never delivered"
        );
        assert_eq!(parse(&pick(&[]), &offered), Choice::Abstained);
        assert_eq!(
            parse(&json!({"action":"search"}), &offered),
            Choice::fallback("invalid_output")
        );
        assert_eq!(
            parse(&json!(null), &offered),
            Choice::fallback("invalid_output")
        );
    }
}
