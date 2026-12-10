//! Query embeddings use recall grants, the approved read space and ordinary
//! provider admission. They never acquire model-management authority.
use super::*;
use crate::memory::retrieval::timing::{self, Stage};
use crate::memory::{
    ports::Permit,
    providers::embeddings,
    retrieval::{provider::Embedding, STAGE_MS},
};
use memory_protocol::memory::{
    jobs::{Purpose, Reference},
    retrieval::ModelSpace,
};
use std::time::Duration;

impl Providers {
    async fn query_pin(&self, r: &Reference, space: &ModelSpace) -> Result<Value> {
        // No state/assignment locks during network time: settings and erasure
        // must remain able to invalidate a call holding budget admission shares.
        // Query vectors depend on query + approved model space, not corpus
        // contents. Unrelated writes must not cancel them. Retrieval rehydrates
        // current candidates after the call; policy/erasure fences still win.
        let pin: Option<Value> = sqlx::query_scalar("SELECT jsonb_build_array(p.space_id,p.revision,c.revision,c.model_space,c.provider_allowed,c.cloud_allowed,e.assignment) FROM memory_embedding_reads p JOIN memory_embedding_spaces e ON e.id=p.space_id AND e.binding_id=p.binding_id JOIN memory_retrieval_config c ON c.binding_id=p.binding_id WHERE p.binding_id=$1 AND e.state='ready' AND e.model_space=$2 AND c.model_space=e.model_space AND c.revision=$3 AND c.provider_allowed AND (c.cloud_allowed OR e.assignment->>'placement'<>'cloud')")
            .bind(r.scope.binding_id).bind(serde_json::to_value(space)?).bind(r.egress_revision).fetch_optional(&self.pool).await?;
        pin.ok_or(Error::Conflict)
    }

    async fn query_admission(
        &self,
        r: &Reference,
        space: &ModelSpace,
        query: &str,
    ) -> Result<(i64, Value, String)> {
        let mut a = self
            .store
            .access(&r.scope, &r.fence, "recall", false)
            .await?;
        let id: Uuid = sqlx::query_scalar("SELECT space_id FROM memory_embedding_reads WHERE binding_id=$1 AND space_id IS NOT NULL")
            .bind(r.scope.binding_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::Unavailable)?;
        let (revision, model) = self.embedding_selection(&mut a, Some(id)).await?;
        if embeddings::space::validate(&model, revision)? != *space {
            return Err(Error::Conflict);
        }
        self.embedding_admission(&mut a, &model, &r.scope.sensitivities)
            .await?;
        let secret = a.secret;
        a.commit().await?;
        self.rerank_current(r).await?;
        let pin = self.query_pin(r, space).await?;
        let cache_key = budget::mac(
            secret,
            &json!({"scope":r.scope,"fence":r.fence,
            "purpose":r.purpose,"space":space,"pin":pin,"query":query}),
        )?;
        Ok((revision, pin, cache_key))
    }

    #[cfg(test)]
    pub(in crate::memory) async fn query_embedding(
        &self,
        r: &Reference,
        space: &ModelSpace,
        query: &str,
    ) -> Result<Embedding> {
        self.query_embedding_bounded(r, space, query, STAGE_MS)
            .await
    }
    pub(in crate::memory) async fn query_embedding_bounded(
        &self,
        r: &Reference,
        space: &ModelSpace,
        query: &str,
        limit_ms: u64,
    ) -> Result<Embedding> {
        self.query_embedding_for_lookup(r, space, query, limit_ms, false)
            .await
    }

    pub(in crate::memory) async fn query_embedding_for_lookup(
        &self,
        r: &Reference,
        space: &ModelSpace,
        query: &str,
        limit_ms: u64,
        cache_only: bool,
    ) -> Result<Embedding> {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(limit_ms.min(STAGE_MS));
        if limit_ms == 0 {
            return Err(Error::Timeout);
        }
        if !matches!(r.purpose, Purpose::Recall | Purpose::Replay)
            || !r.sources.is_empty()
            || r.scope.sensitivities.is_empty()
            || query.trim().is_empty()
            || query.len() > 4000
            || crate::memory::domain::raw_secret_signal(query).is_some()
        {
            return Err(Error::Denied);
        }
        timing::mark(Stage::EmbeddingAdmission);
        let (revision, pin, cache_key) =
            tokio::time::timeout_at(deadline, self.query_admission(r, space, query))
                .await
                .map_err(|_| Error::Timeout)??;
        let cached = self
            .query_cache
            .lock()
            .ok()
            .and_then(|mut cache| cache.get(&cache_key));
        timing::cache(true, cached.is_some());
        if let Some(value) = cached {
            // No provider dispatch, reservation or synthetic success receipt.
            return Ok(value);
        }
        if cache_only {
            return Err(Error::Conflict);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(Error::Timeout);
        }
        let effect = Uuid::new_v4();
        let input = json!({"texts":[query],"purpose":"query","dimensions":space.dimensions});
        let permit = Permit {
            reference: r,
            effect_id: effect,
            internal: true,
        };
        let cancellation = async {
            loop {
                tokio::time::sleep(Duration::from_millis(25)).await;
                if timing::measure(timing::Detail::Cancellation, self.query_pin(r, space)).await?
                    != pin
                {
                    timing::transition(timing::Change::Model, timing::snapshot_started());
                    return Err::<Value, Error>(Error::Cancelled);
                }
            }
        };
        let result = tokio::select! {
            result = tokio::time::timeout_at(timing::dispatch_deadline(deadline, limit_ms.min(STAGE_MS)), self.invoke(&permit, Surface::Embedding, revision, false, false, &input)) => result.unwrap_or(Err(Error::Timeout)),
            result = cancellation => result,
        };
        if matches!(result, Err(Error::Timeout)) {
            timing::timeout();
        }
        // Settlement and final authorization share the original stage budget.
        // If accounting cannot finish, retain the dispatched/unknown-cost row;
        // never relabel it successful or retry a possibly billed call.
        timing::mark(Stage::EmbeddingReceipt);
        let settlement = timing::bounded(deadline, async {
            timing::checkpoint(Stage::EmbeddingReceipt).await;
            if let Err(ref error) = result {
                let failure = adapters::failure_of(error, limit_ms.min(STAGE_MS));
                sqlx::query("UPDATE memory_provider_usage SET state='failed',failure=coalesce(failure,$2),finished_at=clock_timestamp() WHERE id=$1 AND state IN ('reserved','dispatched')")
                    .bind(effect).bind(failure).execute(&self.pool).await?;
            }
            Ok::<_, Error>(())
        }).await;
        let result = result?;
        settlement?;
        timing::mark(Stage::EmbeddingVerification);
        let mut vector: Vec<f64> = timing::bounded(deadline, async {
            timing::checkpoint(Stage::EmbeddingVerification).await;
            self.rerank_current(r).await?;
            if self.query_pin(r, space).await? != pin {
                return Err(Error::Conflict);
            }
            Ok::<_, Error>(serde_json::from_value(result["vectors"][0].clone())?)
        })
        .await?;
        embeddings::space::vector(&mut vector, space.dimensions)?;
        let embedding = Embedding {
            space: space.clone(),
            vector,
        };
        if let Ok(mut cache) = self.query_cache.lock() {
            cache.insert(cache_key, embedding.clone());
        }
        Ok(embedding)
    }
}
