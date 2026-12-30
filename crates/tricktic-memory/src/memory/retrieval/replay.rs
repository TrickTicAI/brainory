//! EX-CORE-23 persists reviewed cases. This seam executes retrieval only.
pub use super::repository::replay::{replay_asked_leg, replay_file_use, AskedLeg, FileUseCase};
use super::*;
use sha2::{Digest, Sha256};
pub(in crate::memory) fn query_digest(q: &Recall) -> Result<String> {
    let mut selection = q.clone();
    selection.automatic_event_id = None;
    selection.composition = None;
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(&selection)?)))
}
impl Retrieval {
    pub async fn replay(
        &self,
        scope: &Scope,
        fence: &Fence,
        mut q: Recall,
        expected: &Snapshot,
        accept_approximate: bool,
    ) -> Result<Value> {
        if q.budget.max_items.unwrap_or(20) > 50 || q.budget.max_tokens.unwrap_or(8000) > 16000 {
            return Err(Error::Invalid);
        }
        q.budget.max_items = Some(q.budget.max_items.unwrap_or(20));
        q.budget.max_tokens = Some(q.budget.max_tokens.unwrap_or(8000));
        let lease = self.store.retrieval_replay_lease(scope).await?;
        let result = self
            .replay_under_lease(scope, fence, q, expected, accept_approximate)
            .await;
        // This transaction holds only the advisory lock. Await release even on
        // rejected snapshots: SQLx's Drop queues rollback, so returning first
        // can incorrectly deny the caller's immediate corrected replay.
        lease.rollback().await?;
        result
    }

    async fn replay_under_lease(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: Recall,
        expected: &Snapshot,
        accept_approximate: bool,
    ) -> Result<Value> {
        let mut a = self.gate(scope, fence).await?;
        let (space, _, cloud, config) = self.config(&mut a).await?;
        // Paid replay requires the budget-reservation port supplied by 24/23.
        if cloud && self.provider.as_ref().is_some_and(|p| p.cloud()) {
            return Err(Error::Unavailable);
        }
        if expected.policy != *fence
            || expected.source_revision != a.snapshot
            || expected.scope != *scope
        {
            return Err(Error::Unavailable);
        }
        let exact = expected.build == BUILD
            && expected.model_space == space
            && expected.configuration_revision == config
            && expected.query_digest == query_digest(&q)?;
        if !exact && !accept_approximate {
            return Err(Error::Unavailable);
        }
        a.commit().await?;

        let hook = q.automatic;
        let mut result = self
            .recall_for(scope, fence, q, hook, Purpose::RecallTest)
            .await?;
        // The initial snapshot must still be the one that actually ran.
        if result["snapshot"]["source_revision"] != expected.source_revision {
            return Err(Error::Unavailable);
        }
        if space.is_some() && result["semantic_available"] != true {
            return Err(Error::Unavailable);
        }
        result["purpose"] = json!("recall_test");
        let actual: Snapshot = serde_json::from_value(result["snapshot"].clone())?;
        let exact = exact
            && actual.configuration_revision == expected.configuration_revision
            && actual.model_space == expected.model_space
            && actual.build == expected.build
            && actual.query_digest == expected.query_digest;
        if !exact && !accept_approximate {
            return Err(Error::Unavailable);
        }
        result["replay_fidelity"] = json!(if exact { "exact" } else { "approximate" });
        result["substitutions"] = if exact {
            json!([])
        } else {
            json!(["retrieval_build_or_model_space"])
        };
        Ok(result)
    }
}

impl Retrieval {
    pub(super) fn evaluation_guard(&self) -> Result<()> {
        // This is an offline fixture facility, never an API for live replay.
        // Scoped providers can enqueue/persist usage outside delivery's transaction.
        if !self.store.context().fixture()
            || self.provider.as_ref().is_some_and(|p| {
                p.cloud() || p.scoped_embeddings().is_some() || p.scoped_reranker().is_some()
            })
        {
            return Err(Error::Denied);
        }
        Ok(())
    }

    /// Pin an authorized synthetic fixture without creating a retrieval receipt.
    pub async fn evaluation_snapshot(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: &Recall,
    ) -> Result<Snapshot> {
        self.evaluation_guard()?;
        super::engine::validate(scope, q)?;
        let mut a = self.gate(scope, fence).await?;
        let (space, _, _, config) = self.config(&mut a).await?;
        let snapshot = Snapshot {
            scope: scope.clone(),
            policy: fence.clone(),
            query_digest: query_digest(q)?,
            source_revision: a.snapshot,
            build: BUILD.into(),
            model_space: space,
            configuration_revision: config,
        };
        a.commit().await?;
        Ok(snapshot)
    }

    /// Full serving selector and delivery, with fake providers and no persisted
    /// receipts/cache/feedback. A changed source, policy, config or query invalidates it.
    pub async fn evaluate(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: Recall,
        expected: &Snapshot,
    ) -> Result<Value> {
        if q.as_of.is_none()
            || q.budget.max_items.is_none_or(|n| n > 50)
            || q.budget.max_tokens.is_none_or(|n| n > 16000)
        {
            return Err(Error::Invalid);
        }
        self.evaluation_guard()?;
        let lease = self.store.retrieval_replay_lease(scope).await?;
        let result = tokio::time::timeout(Duration::from_secs(10), async {
            let before = self.evaluation_snapshot(scope, fence, &q).await?;
            if serde_json::to_value(&before)? != serde_json::to_value(expected)? {
                return Err(Error::Conflict);
            }
            let hook = q.automatic;
            let result = self
                .recall_for(scope, fence, q.clone(), hook, Purpose::Evaluation)
                .await?;
            let after = self.evaluation_snapshot(scope, fence, &q).await?;
            if serde_json::to_value(&after)? != serde_json::to_value(expected)?
                || result["snapshot"] != serde_json::to_value(expected)?
            {
                return Err(Error::Conflict);
            }
            Ok(result)
        })
        .await
        .unwrap_or(Err(Error::Timeout));
        lease.rollback().await?;
        result
    }
}
