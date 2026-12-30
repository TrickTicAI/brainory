//! Optional, independent decision provider. Nothing activates it implicitly.
use super::registry::{Error, Providers, Result};
use crate::memory::store::items::Access;
use memory_protocol::memory::{providers::jev::*, Fence, Scope};
use memory_protocol::Uuid;
use std::{sync::Arc, time::Duration};
use tokio::time::Instant;
mod admission;
mod management;
pub(in crate::memory::providers) mod policy;
#[cfg(test)]
mod tests;
pub(crate) mod wire;
#[derive(Clone)]
pub struct Selector {
    providers: Providers,
    transport: Arc<dyn wire::Transport>,
}
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Settings {
    pub revision: i64,
    pub config: Config,
}
pub(crate) struct Outcome {
    pub answers: Vec<Answer>,
    pub remaining_calls: u64,
    pub remaining_spend: u64,
}
impl Selector {
    pub fn new(providers: Providers) -> Self {
        Self {
            providers,
            transport: Arc::new(wire::Http),
        }
    }
    #[cfg(test)]
    pub(crate) fn fixture(providers: Providers, transport: Arc<dyn wire::Transport>) -> Self {
        Self {
            providers,
            transport,
        }
    }
    #[cfg(test)]
    pub(crate) fn reaches_network(&self) -> bool {
        self.transport.reaches_network()
    }
    pub(in crate::memory) async fn settings(a: &mut Access) -> Result<Settings> {
        let row: Option<(i64, serde_json::Value)> = sqlx::query_as(
            "SELECT revision,configuration FROM memory_jev_config WHERE binding_id=$1 FOR SHARE",
        )
        .bind(a.scope.binding_id)
        .fetch_optional(&mut *a.tx)
        .await?;
        let (revision, config) = match row {
            Some((r, c)) => (r, serde_json::from_value(c)?),
            None => (0, Config::default()),
        };
        management::validate(&config)?;
        Ok(Settings { revision, config })
    }
    /// Caller cancellation drops transport; its durable intent retains the full
    /// reservation. No retry/refund is inferred from an unobserved outcome.
    pub(crate) async fn select(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: &memory_protocol::memory::retrieval::Recall,
        settings: &Settings,
        ids: &[(String, i64)],
        deadline: Instant,
    ) -> Result<Outcome> {
        let deadline =
            deadline.min(Instant::now() + Duration::from_millis(settings.config.deadline_ms));
        tokio::time::timeout_at(
            deadline,
            self.dispatch(scope, fence, q, settings, ids, deadline),
        )
        .await
        .map_err(|_| Error::Timeout)?
    }
    async fn dispatch(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: &memory_protocol::memory::retrieval::Recall,
        settings: &Settings,
        ids: &[(String, i64)],
        deadline: Instant,
    ) -> Result<Outcome> {
        let admitted = self.admit(scope, fence, q, settings, ids).await?;
        let result = wire::send_bounded(
            self.transport.as_ref(),
            admitted.body,
            &admitted.key,
            deadline,
        )
        .await
        .and_then(|body| wire::response(&body, &admitted.candidates, admitted.token_bound));
        // The total deadline also covers accounting. If cancelled, the durable
        // dispatched receipt explicitly remains unknown, with full reservation.
        let (state, tokens, include, exclude, uncertain) = match &result {
            Ok((answers, tokens)) => (
                "succeeded",
                Some(*tokens as i64),
                Some(
                    answers
                        .iter()
                        .filter(|a| a.decision == Decision::Include)
                        .count() as i32,
                ),
                Some(
                    answers
                        .iter()
                        .filter(|a| a.decision == Decision::Exclude)
                        .count() as i32,
                ),
                Some(
                    answers
                        .iter()
                        .filter(|a| a.decision == Decision::Uncertain)
                        .count() as i32,
                ),
            ),
            Err(Error::Timeout) => ("timeout", None, None, None, None),
            Err(_) => ("failed", None, None, None, None),
        };
        sqlx::query("UPDATE memory_jev_usage SET state=$2,input_tokens=$3,included=$4,excluded=$5,uncertain=$6 WHERE id=$1")
            .bind(admitted.effect).bind(state).bind(tokens).bind(include).bind(exclude).bind(uncertain).execute(&self.providers.pool).await?;
        let (answers, _) = result?;
        Ok(Outcome {
            answers,
            remaining_calls: admitted.remaining_calls,
            remaining_spend: admitted.remaining_spend,
        })
    }
}
