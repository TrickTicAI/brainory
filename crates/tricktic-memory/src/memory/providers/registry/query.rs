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
    async fn query_pin<'e>(
        &self,
        db: impl sqlx::PgExecutor<'e>,
        r: &Reference,
        space: &ModelSpace,
    ) -> Result<Value> {
        // No state/assignment locks during network time: settings and erasure
        // must remain able to invalidate a call holding budget admission shares.
        // Query vectors depend on query + approved model space, not corpus
        // contents. Unrelated writes must not cancel them. Retrieval rehydrates
        // current candidates after the call; policy/erasure fences still win.
        let pin: Option<Value> = sqlx::query_scalar("SELECT jsonb_build_array(p.space_id,p.revision,c.revision,c.model_space,c.provider_allowed,c.cloud_allowed,e.assignment) FROM memory_embedding_reads p JOIN memory_embedding_spaces e ON e.id=p.space_id AND e.binding_id=p.binding_id JOIN memory_retrieval_config c ON c.binding_id=p.binding_id WHERE p.binding_id=$1 AND e.state='ready' AND e.model_space=$2 AND c.model_space=e.model_space AND c.revision=$3 AND c.provider_allowed AND (c.cloud_allowed OR e.assignment->>'placement'<>'cloud')")
            .bind(r.scope.binding_id).bind(serde_json::to_value(space)?).bind(r.egress_revision).fetch_optional(db).await?;
        pin.ok_or(Error::Conflict)
    }

    /// Everything this lookup's own scope must allow before it may use a
    /// vector for the text, also one that another lookup asked for.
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
        let (_, account_key) = self
            .embedding_account(&mut a, &model, &r.scope.sensitivities)
            .await?;
        let pin = self.query_pin(&mut *a.tx, r, space).await?;
        a.release().await?;
        // The exact request and the account that pays for it. Each project
        // numbers its own assignment revisions and keeps its own credential
        // reference; neither changes what the provider is sent. The model's
        // `space` names provider, endpoint, region, placement and encoding.
        let secret = self
            .query_cache
            .lock()
            .map_err(|_| Error::Unavailable)?
            .secret();
        let key = budget::mac(
            secret,
            &json!({"tenant":r.scope.tenant_id,"account_key":account_key,"purpose":r.purpose,
            "provider":model.provider,"model":model.model,"model_revision":model.model_revision,
            "catalog_revision":model.catalog_revision,"endpoint":model.endpoint,
            "region":model.region,"placement":model.placement,"parameters":model.parameters,
            "space":model.space,"dimensions":space.dimensions,"query":query}),
        )?;
        Ok((revision, pin, key))
    }

    /// Ends only when the lookup may no longer use the vector it waits for.
    async fn query_revoked(&self, r: &Reference, space: &ModelSpace, pin: &Value) -> Error {
        loop {
            tokio::time::sleep(Duration::from_millis(25)).await;
            let current = timing::measure(
                timing::Detail::Cancellation,
                self.query_pin(&self.pool, r, space),
            )
            .await;
            match current {
                Ok(current) if current == *pin => {}
                Ok(_) => {
                    timing::transition(timing::Change::Model, timing::snapshot_started());
                    return Error::Cancelled;
                }
                Err(e) => return e,
            }
        }
    }
    /// The last check before a vector this lookup asked for itself is used. Its
    /// own admission held the policies until the reply.
    async fn query_verified(&self, r: &Reference, space: &ModelSpace, pin: &Value) -> Result<()> {
        timing::checkpoint(Stage::EmbeddingVerification).await;
        let (live, current) =
            tokio::join!(self.rerank_current(r), self.query_pin(&self.pool, r, space));
        live?;
        if current? != *pin {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    /// Whether a lookup waits for a vector that another one asked for.
    #[cfg(test)]
    pub(in crate::memory) fn query_waits(&self) -> bool {
        self.query_cache.lock().unwrap().waits()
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
            || r.fence.mode == memory_protocol::memory::Mode::Off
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
        if let Some(value) = cached {
            timing::cache(true, true);
            // No provider dispatch, reservation or synthetic success receipt.
            return Ok(Embedding {
                space: space.clone(),
                ..value
            });
        }
        if cache_only {
            timing::cache(true, false);
            return Err(Error::Conflict);
        }
        // Another lookup may be asking for this exact vector. Waiting for its
        // answer is provider time, holds nothing, and ends early when this
        // lookup's own authority changes. If that caller fails or is
        // cancelled, this one asks for itself with its own admission.
        timing::mark(Stage::EmbeddingDispatch);
        let shared = tokio::select! {
            shared = tokio::time::timeout_at(deadline, query_cache::share(&self.query_cache, &cache_key)) => {
                shared.map_err(|_| { timing::timeout(); Error::Timeout })?
            }
            error = self.query_revoked(r, space, &pin) => return Err(error),
        };
        let _turn = match shared {
            query_cache::Shared::Ready(value) => {
                timing::cache(true, true);
                timing::mark(Stage::EmbeddingVerification);
                // The answer came from another scope's call, which held none
                // of this scope's policies. Admit this lookup again in full
                // and use the vector only if it is still the same request.
                let now = timing::bounded(deadline, async {
                    timing::checkpoint(Stage::EmbeddingVerification).await;
                    self.query_admission(r, space, query).await
                })
                .await?;
                if now != (revision, pin, cache_key) {
                    return Err(Error::Conflict);
                }
                return Ok(Embedding {
                    space: space.clone(),
                    ..value
                });
            }
            query_cache::Shared::Ask(turn) => turn,
        };
        timing::cache(true, false);
        timing::mark(Stage::EmbeddingAdmission);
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
        let dispatch = timing::dispatch_deadline(deadline, limit_ms.min(STAGE_MS));
        let result = tokio::select! {
            result = tokio::time::timeout_at(dispatch, self.invoke_with(&permit, Surface::Embedding, revision, false, false, &input, None, Some(dispatch))) => result.unwrap_or(Err(Error::Timeout)),
            error = self.query_revoked(r, space, &pin) => Err(error),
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
                self.settle_failed(r.scope.tenant_id, effect, failure)
                    .await?;
            }
            Ok::<_, Error>(())
        })
        .await;
        let result = result?;
        settlement?;
        timing::mark(Stage::EmbeddingVerification);
        let mut vector: Vec<f64> = timing::bounded(deadline, async {
            self.query_verified(r, space, &pin).await?;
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
