use super::*;
use crate::memory::providers::registry::Error as ProviderError;
use memory_protocol::memory::retrieval::ModelSpace;

pub(super) async fn serving(f: &Fixture) -> (Reference, ModelSpace) {
    let revision = f.ready(256).await;
    let run = id(&f.activate(revision).await);
    f.drain().await;
    f.switch(run, None, false).await;
    let (space, revision): (Value, i64) = sqlx::query_as(
        "SELECT model_space,revision FROM memory_retrieval_config WHERE binding_id=$1",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    (
        Reference {
            scope: f.scope.clone(),
            fence: f.fence.clone(),
            purpose: Purpose::Recall,
            workspace_id: None,
            observation_id: None,
            egress_revision: revision,
            sources: vec![],
        },
        serde_json::from_value(space).unwrap(),
    )
}

#[tokio::test]
async fn approved_query_encoding_uses_read_space_after_assignment_change() {
    let f = Fixture::new(1).await;
    let (r, space) = serving(&f).await;
    f.ready(512).await; // A new assignment does not silently retarget reads.
    let before = f.fake.calls.load(Ordering::SeqCst);
    let e = f
        .providers
        .query_embedding(&r, &space, "synthetic recall")
        .await
        .unwrap();
    assert_eq!(e.space, space);
    assert_eq!(e.vector.len(), 256);
    assert_eq!(e.vector[0], 1.0);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 1);
    assert_eq!(f.fake.seen.lock().unwrap().last().unwrap().2, "query");
    let bad = ModelSpace {
        dimensions: 512,
        ..space.clone()
    };
    assert_eq!(
        f.providers
            .query_embedding(&r, &bad, "synthetic")
            .await
            .unwrap_err(),
        ProviderError::Conflict
    );
    assert!(f
        .providers
        .query_embedding(&r, &space, "password=synthetic-secret")
        .await
        .is_err());
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 1);
}

#[tokio::test]
async fn recall_only_agent_can_embed_but_cannot_bypass_query_sensitivity_policy() {
    let f = Fixture::new(1).await;
    let (mut r, space) = serving(&f).await;
    sqlx::query("UPDATE memory_facade_grants SET actor_kind='agent',token_hash=$2,capabilities=ARRAY['recall'],revision=revision+1 WHERE id=$1")
        .bind(f.grant)
        .bind(crate::auth::hash_secret(&Uuid::new_v4().to_string()))
        .execute(&f.pool).await.unwrap();
    r.scope.grant_revision += 1;
    r.scope.actor_kind = ActorKind::Agent;
    r.scope.capabilities = vec!["recall".into()];
    f.providers
        .query_embedding(&r, &space, "synthetic agent recall")
        .await
        .unwrap();
    let before = f.fake.calls.load(Ordering::SeqCst);
    sqlx::query(
        "UPDATE memory_facade_grants SET sensitivities=ARRAY['normal','sensitive'],revision=revision+1 WHERE id=$1",
    )
    .bind(f.grant)
    .execute(&f.pool)
    .await
    .unwrap();
    r.scope.grant_revision += 1;
    r.scope.sensitivities.push("sensitive".into());
    assert_eq!(
        f.providers
            .query_embedding(&r, &space, "synthetic private query")
            .await
            .unwrap_err(),
        ProviderError::Denied
    );
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), before);
}

#[tokio::test]
async fn unknown_query_is_not_retried_and_read_policy_change_cancels_in_flight() {
    let f = Fixture::new(1).await;
    let (r, space) = serving(&f).await;
    let before = f.fake.calls.load(Ordering::SeqCst);
    f.fake.behavior.store(2, Ordering::SeqCst);
    assert_eq!(
        f.providers
            .query_embedding(&r, &space, "synthetic unknown")
            .await
            .unwrap_err(),
        ProviderError::Unknown
    );
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 1);
    f.fake.behavior.store(3, Ordering::SeqCst);
    let call = f.providers.query_embedding(&r, &space, "synthetic pending");
    let change = async {
        f.fake.started.notified().await;
        sqlx::query("UPDATE memory_retrieval_config SET cloud_allowed=false WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .execute(&f.pool)
            .await
            .unwrap();
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        tokio::join!(call, change)
    })
    .await
    .unwrap();
    assert!(matches!(
        result,
        Err(ProviderError::Conflict | ProviderError::Cancelled)
    ));
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 2);
    assert!(f
        .providers
        .query_embedding(&r, &space, "synthetic denied")
        .await
        .is_err());
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 2);
    let uncertain: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_provider_usage WHERE state='failed' AND cost->>'source'='unknown'")
        .fetch_one(&f.pool).await.unwrap();
    assert!(uncertain >= 2);
}

#[tokio::test]
async fn composed_recall_uses_scoped_query_embedding() {
    let f = Fixture::new(1).await;
    serving(&f).await;
    let before = f.fake.calls.load(Ordering::SeqCst);
    let retrieval = crate::memory::retrieval::Retrieval {
        store: f.store.clone(),
        provider: Some(Arc::new(
            crate::memory::providers::rerank::retrieval::RetrievalProvider::scoped(
                crate::memory::providers::rerank::Rerank::new(
                    f.pool.clone(),
                    AuthoritySelection::OwnedFixture,
                    f.providers.clone(),
                ),
            ),
        )),
    };
    let q = memory_protocol::memory::retrieval::Recall {
        query: "synthetic".into(),
        ..Default::default()
    };
    retrieval
        .recall(&f.scope, &f.fence, q, false)
        .await
        .unwrap();
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 1);
    assert_eq!(f.fake.seen.lock().unwrap().last().unwrap().2, "query");
}

#[tokio::test]
async fn scoped_failures_return_lexical_results_with_class_and_receipts() {
    let f = Fixture::new(2).await;
    // Only the injected provider delay consumes the retrieval budget. Host SQL
    // latency must not exhaust the accounting reserve before its receipt lands.
    let _clock = crate::memory::retrieval::timing::test_clock::pause().await;
    serving(&f).await;
    let retrieval = crate::memory::retrieval::Retrieval {
        store: f.store.clone(),
        provider: Some(Arc::new(
            crate::memory::providers::rerank::retrieval::RetrievalProvider::scoped(
                crate::memory::providers::rerank::Rerank::new(
                    f.pool.clone(),
                    AuthoritySelection::OwnedFixture,
                    f.providers.clone(),
                ),
            ),
        )),
    };
    for (behavior, class, reason) in [
        (1, "quota", "rate_limited"),
        (2, "unknown", "transport_unknown"),
        (3, "timeout", "latency_budget_exceeded"),
        (4, "invalid_output", "invalid_output"),
    ] {
        for automatic in [false, true] {
            sqlx::query("DELETE FROM memory_retrieval_cache WHERE binding_id=$1")
                .bind(f.scope.binding_id)
                .execute(&f.pool)
                .await
                .unwrap();
            f.fake.behavior.store(behavior, Ordering::SeqCst);
            let q = memory_protocol::memory::retrieval::Recall {
                query_source: Some("task_start".into()),
                query: "Synthetic durable fact".into(),
                automatic,
                ..Default::default()
            };
            let call = retrieval.recall(&f.scope, &f.fence, q, automatic);
            let delay = async {
                if behavior == 3 {
                    f.fake.started.notified().await;
                    // Expire dispatch while leaving the original 50ms receipt
                    // reserve intact; database I/O cannot advance this clock.
                    tokio::time::advance(std::time::Duration::from_millis(
                        crate::memory::retrieval::STAGE_MS - 49,
                    ))
                    .await;
                }
            };
            let (reply, ()) = tokio::join!(call, delay);
            let reply = reply.unwrap();
            assert_eq!(reply["degraded"], true);
            assert_eq!(reply["degradation"]["reason"], reason);
            assert_eq!(reply["semantic_available"], false);
            assert!(
                !reply["items"].as_array().unwrap().is_empty(),
                "automatic={automatic}: {reply}"
            );
            assert!(reply["recall_id"].is_string());
            let failure: Value = sqlx::query_scalar("SELECT failure FROM memory_provider_usage WHERE purpose='recall' ORDER BY created_at DESC LIMIT 1").fetch_one(&f.pool).await.unwrap();
            assert_eq!(failure["class"], class);
        }
    }
    let quality = crate::memory::quality::Quality::new(f.store.clone());
    let report = quality.scorecard(&f.scope, &f.fence, 1).await.unwrap();
    let availability = &report["today"]["inputs"]["lookup_reliability"];
    assert_eq!(availability["completed"], 8);
    assert_eq!(availability["degraded"], 8);
    assert_eq!(availability["failure_rate"], 0.0);
    assert_eq!(availability["degraded_rate"], 1.0);
    assert_eq!(
        availability["providers"]["memory.embedding"]["failure_classes"]["timeout"]["count"],
        2
    );
    let learning: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_feedback WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(learning, 0);
    tokio::time::resume();
}

#[tokio::test]
async fn query_retries_once_only_when_nothing_was_sent() {
    let f = Fixture::new(1).await;
    let (r, space) = serving(&f).await;
    f.fake.calls.store(0, Ordering::SeqCst);
    f.fake.behavior.store(6, Ordering::SeqCst);
    f.providers
        .query_embedding(&r, &space, "synthetic safe retry")
        .await
        .unwrap();
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 2);
    let attempts: i32 = sqlx::query_scalar("SELECT attempts FROM memory_provider_usage WHERE purpose='recall' ORDER BY created_at DESC LIMIT 1").fetch_one(&f.pool).await.unwrap();
    assert_eq!(attempts, 2);
}

#[tokio::test]
async fn unrelated_corpus_write_does_not_cancel_query_embedding() {
    let f = Fixture::new(1).await;
    let _clock = crate::memory::retrieval::timing::test_clock::pause().await;
    let (r, space) = serving(&f).await;
    f.fake.behavior.store(3, Ordering::SeqCst);
    let call = f
        .providers
        .query_embedding(&r, &space, "synthetic concurrent recall");
    let write = async {
        f.fake.started.notified().await;
        sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1")
            .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
        // The former pin polled every 25ms and cancelled on this unrelated write.
        tokio::time::advance(std::time::Duration::from_millis(100)).await;
        f.fake.release.notify_one();
    };
    let (reply, ()) = tokio::join!(call, write);
    assert!(
        reply.is_ok(),
        "unrelated corpus revision cancelled embedding: {reply:?}"
    );
    let result:(String,Option<Value>)=sqlx::query_as("SELECT state,failure FROM memory_provider_usage WHERE purpose='recall' ORDER BY created_at DESC LIMIT 1").fetch_one(&f.pool).await.unwrap();
    assert_eq!(result.0, "succeeded");
    assert_eq!(result.1, None);
    tokio::time::resume();
}

#[tokio::test]
async fn query_cache_reuses_only_current_authorized_space_and_never_failed_calls() {
    let f = Fixture::new(1).await;
    let (mut r, space) = serving(&f).await;
    let before = f.fake.calls.load(Ordering::SeqCst);
    let query = "synthetic cached query";
    f.providers
        .query_embedding(&r, &space, query)
        .await
        .unwrap();
    // Corpus changes do not invalidate a query vector; clone shares the cache.
    sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.providers
        .clone()
        .query_embedding(&r, &space, query)
        .await
        .unwrap();
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 1);
    let receipts: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_provider_usage WHERE purpose='recall'")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(receipts, 1, "a cache hit must not invent provider usage");
    sqlx::query("UPDATE memory_retrieval_config SET revision=revision+1 WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        f.providers
            .query_embedding(&r, &space, query)
            .await
            .unwrap_err(),
        ProviderError::Conflict
    );
    r.egress_revision += 1;
    f.providers
        .query_embedding(&r, &space, query)
        .await
        .unwrap();
    // EX-298: the vector depends on the text and the model, so a new settings
    // revision that still allows the call may use it. Each lookup is admitted
    // under its own current settings first, as the refusals here show.
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 1);
    f.fake.behavior.store(2, Ordering::SeqCst);
    for _ in 0..2 {
        assert_eq!(
            f.providers
                .query_embedding(&r, &space, "synthetic failed query")
                .await
                .unwrap_err(),
            ProviderError::Unknown
        );
    }
    assert_eq!(
        f.fake.calls.load(Ordering::SeqCst),
        before + 3,
        "uncertain calls are never retried or cached"
    );
    sqlx::query("UPDATE memory_retrieval_config SET cloud_allowed=false WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(f
        .providers
        .query_embedding(&r, &space, query)
        .await
        .is_err());
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 3);
}

#[tokio::test]
async fn query_stage_budget_includes_waiting_for_database_admission() {
    let f = Fixture::new(1).await;
    let (r, space) = serving(&f).await;
    let before = f.fake.calls.load(Ordering::SeqCst);
    let mut lock = f.pool.begin().await.unwrap();
    sqlx::query("SELECT binding_id FROM memory_item_store_state WHERE binding_id=$1 FOR UPDATE")
        .bind(f.scope.binding_id)
        .execute(&mut *lock)
        .await
        .unwrap();
    let result = tokio::time::timeout(
        std::time::Duration::from_millis(500),
        f.providers
            .query_embedding_bounded(&r, &space, "synthetic blocked query", 50),
    )
    .await
    .unwrap();
    assert_eq!(result.unwrap_err(), ProviderError::Timeout);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), before);
    lock.rollback().await.unwrap();
}
