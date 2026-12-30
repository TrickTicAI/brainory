use super::*;

struct AnnouncedEmbedding(tokio::sync::Notify);
#[async_trait::async_trait]
impl provider::Provider for AnnouncedEmbedding {
    fn space(&self) -> ModelSpace {
        space()
    }
    fn cloud(&self) -> bool {
        false
    }
    async fn embed(&self, _: &str) -> std::result::Result<provider::Embedding, ()> {
        self.0.notify_one();
        Ok(provider::Embedding {
            space: space(),
            vector: vec![1.0, 0.0],
        })
    }
    async fn rerank(
        &self,
        _: &str,
        _: &[provider::Document],
    ) -> std::result::Result<Vec<(String, f32)>, ()> {
        Err(())
    }
}

#[tokio::test]
async fn candidate_scan_cannot_consume_embedding_budget_before_dispatch() {
    // The access-exclusive lock below must only block this test's candidate scan.
    let (pool, _scratch) = crate::db::scratch::ScratchDatabase::migrated("candidatescan").await;
    let mut f = empty_fixture_with_pool(pool).await;
    import(&f, vec![version(f.record.clone())]).await.unwrap();
    provider(&mut f, false, false).await;
    let p = Arc::new(AnnouncedEmbedding(tokio::sync::Notify::new()));
    f.retrieval.provider = Some(p.clone());
    let mut lock = f.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE memory_item_versions IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();
    let (result, ()) = tokio::join!(
        f.retrieval.recall(&f.scope, &f.fence, query(), false),
        async {
            // Before this fix the lexical prefetch blocked here and embedding
            // could not start. The outer deadline still bounds later SQL work.
            let sent = tokio::time::timeout(Duration::from_secs(2), p.0.notified()).await;
            lock.rollback().await.unwrap();
            assert!(sent.is_ok(), "embedding waited behind the candidate scan");
        }
    );
    let result = result.unwrap();
    assert_eq!(result["semantic_available"], true);
    assert_eq!(result["memory_item_ids"][0], f.record.id);
}
pub(super) fn space() -> ModelSpace {
    ModelSpace {
        model: "fixture".into(),
        revision: "1".into(),
        dimensions: 2,
        normalization: "unit".into(),
        query_encoding: "query".into(),
        document_encoding: "document".into(),
        assignment_revision: 1,
    }
}
struct Spy {
    pool: crate::db::PgPool,
    binding: Uuid,
    off: bool,
    slow: bool,
}
#[async_trait::async_trait]
impl provider::Provider for Spy {
    fn space(&self) -> ModelSpace {
        space()
    }
    fn cloud(&self) -> bool {
        false
    }
    async fn embed(&self, _: &str) -> std::result::Result<provider::Embedding, ()> {
        if self.off {
            sqlx::query("UPDATE memory_item_store_state SET mode='off',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1").bind(self.binding).execute(&self.pool).await.unwrap();
        }
        if self.slow {
            tokio::time::advance(Duration::from_millis(STAGE_MS + 1)).await;
            std::future::pending::<()>().await;
        }
        Ok(provider::Embedding {
            space: space(),
            vector: vec![1.0, 0.0],
        })
    }
    async fn rerank(
        &self,
        _: &str,
        docs: &[provider::Document],
    ) -> std::result::Result<Vec<(String, f32)>, ()> {
        Ok(docs.iter().map(|d| (d.id.clone(), 12.0)).collect())
    }
}
pub(super) async fn provider(f: &mut Fixture, off: bool, slow: bool) {
    sqlx::query("INSERT INTO memory_retrieval_config(binding_id,model_space,provider_allowed) VALUES($1,$2,true)").bind(f.scope.binding_id).bind(serde_json::to_value(space()).unwrap()).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_retrieval_vectors(tenant_id,item_id,item_revision,model_space,embedding) VALUES($1,$2,1,$3,ARRAY[1.0,0.0]::double precision[])").bind(f.scope.tenant_id).bind(&f.record.id).bind(serde_json::to_value(space()).unwrap()).execute(&f.pool).await.unwrap();
    f.retrieval.provider = Some(Arc::new(Spy {
        pool: f.pool.clone(),
        binding: f.scope.binding_id,
        off,
        slow,
    }));
}
#[tokio::test]
async fn semantic_and_late_policy_response() {
    let mut f = fixture().await;
    provider(&mut f, false, false).await;
    let r = f
        .retrieval
        .recall(
            &f.scope,
            &f.fence,
            Recall {
                query: "unrelatedsemanticquery".into(),
                ..query()
            },
            false,
        )
        .await
        .unwrap();
    assert_eq!(r["semantic_available"], true);
    // An unknown score contract retains its original fallback behavior. The
    // controlled vector exercises admission, not semantic answerability.
    assert_eq!(r["memory_item_ids"][0], f.record.id);
    let mut f = fixture().await;
    provider(&mut f, true, false).await;
    assert_eq!(
        f.retrieval
            .recall(&f.scope, &f.fence, query(), false)
            .await
            .unwrap_err(),
        Error::Conflict
    );
}

#[tokio::test]
async fn mem111_revoked_policy_does_not_spend_a_benign_snapshot_retry() {
    let mut f = fixture().await;
    provider(&mut f, true, false).await;
    let _clock = timing::test_clock::pause().await;
    let result = f.retrieval.recall(&f.scope, &f.fence, query(), false).await;
    tokio::time::resume();
    assert_eq!(result.unwrap_err(), Error::Conflict);
    let timing: Value =
        sqlx::query_scalar("SELECT timing FROM memory_recall_observations WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(
        timing["attempts"], 1,
        "revoked policy is not a benign corpus/model transition"
    );
    let receipts: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_receipts WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(receipts, 0);
}
#[tokio::test]
async fn timeout_lexical_and_snapshot_replay() {
    let mut f = fixture().await;
    provider(&mut f, false, true).await;
    let _clock = timing::test_clock::pause().await;
    let r = f
        .retrieval
        .recall(&f.scope, &f.fence, query(), true)
        .await
        .unwrap();
    tokio::time::resume();
    assert_eq!(r["degradation"]["reason"], "latency_budget_exceeded");
    assert_eq!(r["semantic_available"], false);
    let f = fixture().await;
    let r = f
        .retrieval
        .recall(&f.scope, &f.fence, query(), false)
        .await
        .unwrap();
    let mut snapshot: Snapshot = serde_json::from_value(r["snapshot"].clone()).unwrap();
    assert_eq!(
        f.retrieval
            .replay(&f.scope, &f.fence, query(), &snapshot, false)
            .await
            .unwrap()["replay_fidelity"],
        "exact"
    );
    snapshot.source_revision += 1;
    assert_eq!(
        f.retrieval
            .replay(&f.scope, &f.fence, query(), &snapshot, true)
            .await
            .unwrap_err(),
        Error::Unavailable
    );
}

#[tokio::test]
async fn replay_rejects_changed_identity_settings_and_concurrent_run() {
    let f = fixture().await;
    let r = f
        .retrieval
        .recall(&f.scope, &f.fence, query(), false)
        .await
        .unwrap();
    let mut snapshot: Snapshot = serde_json::from_value(r["snapshot"].clone()).unwrap();
    snapshot.scope.actor_id = Uuid::new_v4();
    assert_eq!(
        f.retrieval
            .replay(&f.scope, &f.fence, query(), &snapshot, true)
            .await
            .unwrap_err(),
        Error::Unavailable
    );
    snapshot.scope = f.scope.clone();
    // A rejected replay must have released its cross-process lease before it
    // returns; a new request must not race a queued transaction rollback.
    f.store
        .retrieval_replay_lease(&f.scope)
        .await
        .unwrap()
        .rollback()
        .await
        .unwrap();
    snapshot.build = "unavailable-old-build".into();
    assert_eq!(
        f.retrieval
            .replay(&f.scope, &f.fence, query(), &snapshot, false)
            .await
            .unwrap_err(),
        Error::Unavailable
    );
    f.store
        .retrieval_replay_lease(&f.scope)
        .await
        .unwrap()
        .rollback()
        .await
        .unwrap();
    assert_eq!(
        f.retrieval
            .replay(&f.scope, &f.fence, query(), &snapshot, true)
            .await
            .unwrap()["replay_fidelity"],
        "approximate"
    );
    let lease = f.store.retrieval_replay_lease(&f.scope).await.unwrap();
    assert_eq!(
        f.retrieval
            .replay(&f.scope, &f.fence, query(), &snapshot, true)
            .await
            .unwrap_err(),
        Error::Unavailable
    );
    drop(lease);
    let mut q = query();
    q.budget.max_items = Some(51);
    assert_eq!(
        f.retrieval
            .replay(&f.scope, &f.fence, q, &snapshot, true)
            .await
            .unwrap_err(),
        Error::Invalid
    );
}

struct SlowRerank;
#[async_trait::async_trait]
impl provider::Provider for SlowRerank {
    fn space(&self) -> ModelSpace {
        space()
    }
    fn cloud(&self) -> bool {
        false
    }
    async fn embed(&self, _: &str) -> std::result::Result<provider::Embedding, ()> {
        Ok(provider::Embedding {
            space: space(),
            vector: vec![1.0, 0.0],
        })
    }
    async fn rerank(
        &self,
        _: &str,
        _: &[provider::Document],
    ) -> std::result::Result<Vec<(String, f32)>, ()> {
        tokio::time::advance(Duration::from_millis(STAGE_MS + 1)).await;
        std::future::pending().await
    }
}
#[tokio::test]
async fn rerank_timeout_preserves_fused_semantic_results_and_incompatible_vectors_do_not_match() {
    let mut f = fixture().await;
    provider(&mut f, false, false).await;
    let mut record = f.record.clone();
    record.id = "mem_lexical".into();
    record.lineage_id = Uuid::new_v4();
    record.title = "Synthetic second fact".into();
    let mut v = version(record);
    v.sources[0].id = "source-second".into();
    import(&f, vec![v]).await.unwrap();
    f.retrieval.provider = Some(Arc::new(SlowRerank));
    let _clock = timing::test_clock::pause().await;
    let result = f
        .retrieval
        .recall(&f.scope, &f.fence, query(), true)
        .await
        .unwrap();
    assert_eq!(result["semantic_available"], true);
    assert_eq!(result["degradation"]["stage"], "rerank");
    assert_eq!(
        result["degradation"]["fallback_retriever"],
        "postgres_pgvector_hybrid_v1"
    );
    let mut other = space();
    other.revision = "incompatible".into();
    sqlx::query("UPDATE memory_retrieval_vectors SET model_space=$2 WHERE tenant_id=$1")
        .bind(f.scope.tenant_id)
        .bind(serde_json::to_value(other).unwrap())
        .execute(&f.pool)
        .await
        .unwrap();
    let q = Recall {
        query: "onlysemanticunanswerable".into(),
        ..query()
    };
    assert_eq!(
        f.retrieval
            .recall(&f.scope, &f.fence, q, false)
            .await
            .unwrap()["items"],
        json!([])
    );
}

#[tokio::test]
async fn replay_receipts_export_is_content_free_and_not_learning() {
    let f = fixture().await;
    let r = f
        .retrieval
        .recall(&f.scope, &f.fence, query(), false)
        .await
        .unwrap();
    let snapshot = serde_json::from_value(r["snapshot"].clone()).unwrap();
    f.retrieval
        .replay(&f.scope, &f.fence, query(), &snapshot, false)
        .await
        .unwrap();
    let exported = f
        .retrieval
        .export_receipts(&f.scope, &f.fence, None)
        .await
        .unwrap();
    assert_eq!(exported["items"].as_array().unwrap().len(), 2);
    assert!(exported["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["purpose"] == "recall_test"));
    assert!(!exported.to_string().contains(&f.record.content));
    assert!(!exported.to_string().contains("implicit.v1"));
    let inventory = f
        .retrieval
        .enumerate_derived(&f.scope, &f.fence)
        .await
        .unwrap();
    assert_eq!(
        f.retrieval
            .export_derived(
                &f.scope,
                &f.fence,
                inventory["snapshot_revision"].as_i64().unwrap(),
                None
            )
            .await
            .unwrap()["vectors"],
        json!([])
    );
}
/// A weak but genuine Voyage-scale match: cosine 0.3 against the stored vector.
struct Calibrated {
    model: &'static str,
}
#[async_trait::async_trait]
impl provider::Provider for Calibrated {
    fn space(&self) -> ModelSpace {
        ModelSpace {
            model: self.model.into(),
            ..space()
        }
    }
    fn cloud(&self) -> bool {
        false
    }
    async fn embed(&self, _: &str) -> std::result::Result<provider::Embedding, ()> {
        Ok(provider::Embedding {
            space: self.space(),
            vector: vec![0.3, (1.0f64 - 0.09).sqrt()],
        })
    }
    async fn rerank(
        &self,
        _: &str,
        _: &[provider::Document],
    ) -> std::result::Result<Vec<(String, f32)>, ()> {
        Err(())
    }
}
#[tokio::test]
async fn voyage_space_cutoffs_keep_matches_the_legacy_floor_drops() {
    for (model, expected) in [
        ("fixture", 0),
        ("openrouter-voyage:voyageai/voyage-4-large", 1),
    ] {
        let mut f = fixture().await;
        let p = Calibrated { model };
        let space = serde_json::to_value(provider::Provider::space(&p)).unwrap();
        sqlx::query("INSERT INTO memory_retrieval_config(binding_id,model_space,provider_allowed) VALUES($1,$2,true)").bind(f.scope.binding_id).bind(&space).execute(&f.pool).await.unwrap();
        sqlx::query("INSERT INTO memory_retrieval_vectors(tenant_id,item_id,item_revision,model_space,embedding) VALUES($1,$2,1,$3,ARRAY[1.0,0.0]::double precision[])").bind(f.scope.tenant_id).bind(&f.record.id).bind(&space).execute(&f.pool).await.unwrap();
        f.retrieval.provider = Some(Arc::new(p));
        let r = f
            .retrieval
            .recall(
                &f.scope,
                &f.fence,
                Recall {
                    query: "unrelatedsemanticquery".into(),
                    ..query()
                },
                false,
            )
            .await
            .unwrap();
        assert_eq!(r["semantic_available"], true, "{model}");
        assert_eq!(
            r["memory_item_ids"].as_array().unwrap().len(),
            expected,
            "{model}: {r}"
        );
    }
}

struct CorpusWriter {
    pool: crate::db::PgPool,
    binding: Uuid,
}
#[async_trait::async_trait]
impl provider::Provider for CorpusWriter {
    fn space(&self) -> ModelSpace {
        space()
    }
    fn cloud(&self) -> bool {
        false
    }
    async fn embed(&self, _: &str) -> std::result::Result<provider::Embedding, ()> {
        sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1")
            .bind(self.binding).execute(&self.pool).await.unwrap();
        Ok(provider::Embedding {
            space: space(),
            vector: vec![1.0, 0.0],
        })
    }
    async fn rerank(
        &self,
        _: &str,
        _: &[provider::Document],
    ) -> std::result::Result<Vec<(String, f32)>, ()> {
        Err(())
    }
}
#[tokio::test]
async fn recall_refreshes_candidates_after_unrelated_corpus_change() {
    let mut f = fixture().await;
    provider(&mut f, false, false).await;
    f.retrieval.provider = Some(Arc::new(CorpusWriter {
        pool: f.pool.clone(),
        binding: f.scope.binding_id,
    }));
    let reply = f
        .retrieval
        .recall(&f.scope, &f.fence, query(), false)
        .await
        .unwrap();
    assert_eq!(reply["semantic_available"], true);
    assert_eq!(reply["memory_item_ids"][0], f.record.id);
    let revision: i64 = sqlx::query_scalar(
        "SELECT snapshot_revision FROM memory_item_store_state WHERE binding_id=$1",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(reply["snapshot"]["source_revision"], revision);
}

struct ChangingProvider {
    pool: crate::db::PgPool,
    binding: Uuid,
    embedding_calls: std::sync::atomic::AtomicUsize,
    rerank_calls: std::sync::atomic::AtomicUsize,
    config_change: bool,
    always_change: bool,
    fail_embedding: bool,
    fail_rerank: bool,
}
#[async_trait::async_trait]
impl provider::Provider for ChangingProvider {
    fn space(&self) -> ModelSpace {
        space()
    }
    fn cloud(&self) -> bool {
        false
    }
    async fn embed(&self, _: &str) -> std::result::Result<provider::Embedding, ()> {
        let call = self
            .embedding_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.config_change && (call == 0 || self.always_change) {
            sqlx::query(
                "UPDATE memory_retrieval_config SET revision=revision+1 WHERE binding_id=$1",
            )
            .bind(self.binding)
            .execute(&self.pool)
            .await
            .unwrap();
        }
        if self.fail_embedding {
            return Err(());
        }
        Ok(provider::Embedding {
            space: space(),
            vector: vec![1.0, 0.0],
        })
    }
    async fn rerank(
        &self,
        _: &str,
        docs: &[provider::Document],
    ) -> std::result::Result<Vec<(String, f32)>, ()> {
        self.rerank_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1")
            .bind(self.binding).execute(&self.pool).await.unwrap();
        if self.fail_rerank {
            return Err(());
        }
        Ok(docs.iter().map(|d| (d.id.clone(), 12.0)).collect())
    }
}
#[tokio::test]
async fn configuration_refresh_is_once_and_keeps_one_lookup_observation() {
    for always_change in [false, true] {
        let mut f = fixture().await;
        provider(&mut f, false, false).await;
        let spy = Arc::new(ChangingProvider {
            pool: f.pool.clone(),
            binding: f.scope.binding_id,
            embedding_calls: Default::default(),
            rerank_calls: Default::default(),
            config_change: true,
            always_change,
            fail_embedding: false,
            fail_rerank: false,
        });
        f.retrieval.provider = Some(spy.clone());
        // Configuration refresh is a semantic assertion, not a latency test.
        // A blocking guard inhibits paused-time auto-advance while real database
        // I/O is pending. Dropping `release_clock` also releases it on panic.
        let (release_clock, wait) = std::sync::mpsc::channel::<()>();
        let (ready, started) = tokio::sync::oneshot::channel();
        let clock_guard = tokio::task::spawn_blocking(move || {
            ready.send(()).unwrap();
            let _ = wait.recv();
        });
        started.await.unwrap();
        tokio::time::pause();
        let result = f.retrieval.recall(&f.scope, &f.fence, query(), false).await;
        tokio::time::resume();
        drop(release_clock);
        clock_guard.await.unwrap();
        if always_change {
            assert_eq!(result.unwrap_err(), Error::Conflict);
        } else {
            let reply = result.unwrap();
            assert_eq!(reply["semantic_available"], true);
            assert_eq!(reply["snapshot"]["configuration_revision"], 2);
        }
        assert_eq!(
            spy.embedding_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            2
        );
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM memory_recall_observations WHERE binding_id=$1",
        )
        .bind(f.scope.binding_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        assert_eq!(count, 1);
    }
}
#[tokio::test]
async fn post_rerank_corpus_change_refreshes_selection_without_repeat_provider_calls() {
    let mut f = fixture().await;
    provider(&mut f, false, false).await;
    let mut record = f.record.clone();
    record.id = "mem_second".into();
    record.lineage_id = Uuid::new_v4();
    let mut v = version(record);
    v.sources[0].id = "source-second".into();
    import(&f, vec![v]).await.unwrap();
    let spy = Arc::new(ChangingProvider {
        pool: f.pool.clone(),
        binding: f.scope.binding_id,
        embedding_calls: Default::default(),
        rerank_calls: Default::default(),
        config_change: false,
        always_change: false,
        fail_embedding: false,
        fail_rerank: false,
    });
    f.retrieval.provider = Some(spy.clone());
    let reply = f
        .retrieval
        .recall(&f.scope, &f.fence, query(), false)
        .await
        .unwrap();
    assert_eq!(reply["semantic_available"], true);
    assert!(reply["degradation"].is_null());
    assert_eq!(
        spy.embedding_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    assert_eq!(
        spy.rerank_calls.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    let snapshot: i64 = sqlx::query_scalar(
        "SELECT snapshot_revision FROM memory_item_store_state WHERE binding_id=$1",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(reply["snapshot"]["source_revision"], snapshot);
}

#[tokio::test]
async fn second_conflict_after_ranking_only_recovers_an_unchanged_offer() {
    use std::sync::atomic::{AtomicBool, Ordering};
    for (hook, change_offer) in [(true, false), (false, false), (false, true)] {
        let mut f = fixture().await;
        provider(&mut f, false, false).await;
        let mut second = version(f.record.clone());
        second.record.id = "mem_second".into();
        second.record.lineage_id = Uuid::new_v4();
        second.sources[0].id = "source-second".into();
        import(&f, vec![second]).await.unwrap();
        // The first embedding changes model revision; the second attempt
        // finishes ranking just as its corpus revision advances.
        let spy = Arc::new(ChangingProvider {
            pool: f.pool.clone(),
            binding: f.scope.binding_id,
            embedding_calls: Default::default(),
            rerank_calls: Default::default(),
            config_change: true,
            always_change: false,
            fail_embedding: false,
            fail_rerank: false,
        });
        f.retrieval.provider = Some(spy.clone());
        let f = Arc::new(f);
        let writer = f.clone();
        let inserted = Arc::new(AtomicBool::new(false));
        let change = Arc::new(move |stage| {
            let f = writer.clone();
            let inserted = inserted.clone();
            Box::pin(async move {
                if change_offer
                    && stage == timing::Stage::PostRerankAuthorization
                    && !inserted.swap(true, Ordering::SeqCst)
                {
                    let mut third = version(f.record.clone());
                    third.record.id = "mem_third".into();
                    third.record.lineage_id = Uuid::new_v4();
                    third.sources[0].id = "source-third".into();
                    import(&f, vec![third]).await.unwrap();
                }
            }) as std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
        });
        let _clock = timing::test_clock::pause().await;
        let result = timing::TEST_STAGE
            .scope(
                change,
                f.retrieval.recall(&f.scope, &f.fence, query(), hook),
            )
            .await;
        tokio::time::resume();
        let reply = result.unwrap();
        assert_eq!(reply["semantic_available"], true);
        assert!(reply["degradation"].is_null());
        let current: i64 = sqlx::query_scalar(
            "SELECT snapshot_revision FROM memory_item_store_state WHERE binding_id=$1",
        )
        .bind(f.scope.binding_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        assert_eq!(reply["snapshot"]["source_revision"], current);
        // EX-295: a new memory never makes a recall fail. The next one has it.
        assert!(!reply["memory_item_ids"]
            .as_array()
            .unwrap()
            .contains(&json!("mem_third")));
        assert_eq!(spy.embedding_calls.load(Ordering::SeqCst), 2);
        assert_eq!(spy.rerank_calls.load(Ordering::SeqCst), 1);
        let attempts: i32 = sqlx::query_scalar(
            "SELECT (timing->>'attempts')::int FROM memory_recall_observations WHERE binding_id=$1",
        )
        .bind(f.scope.binding_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        // EX-295: a moved number alone repeats nothing. The first attempt ends
        // with the changed model settings.
        assert_eq!(attempts, 2);
    }
}

#[tokio::test]
async fn snapshot_retry_never_repeats_failed_provider_dispatch() {
    for fail_embedding in [true, false] {
        let mut f = fixture().await;
        provider(&mut f, false, false).await;
        let mut record = f.record.clone();
        record.id = "mem_second".into();
        record.lineage_id = Uuid::new_v4();
        let mut v = version(record);
        v.sources[0].id = "source-second".into();
        import(&f, vec![v]).await.unwrap();
        let spy = Arc::new(ChangingProvider {
            pool: f.pool.clone(),
            binding: f.scope.binding_id,
            embedding_calls: Default::default(),
            rerank_calls: Default::default(),
            config_change: fail_embedding,
            always_change: false,
            fail_embedding,
            fail_rerank: !fail_embedding,
        });
        f.retrieval.provider = Some(spy.clone());
        // The embedding failure already consumes the allowed snapshot retry;
        // skip an independent rerank mutation in that case.
        let q = Recall {
            rerank: fail_embedding.then(|| json!({"enabled":false})),
            ..query()
        };
        let reply = f
            .retrieval
            .recall(&f.scope, &f.fence, q, false)
            .await
            .unwrap();
        assert_eq!(reply["degraded"], true);
        assert_eq!(reply["degradation"]["reason"], "backend_unavailable");
        assert_eq!(
            reply["degradation"]["stage"],
            if fail_embedding {
                "embedding"
            } else {
                "rerank"
            }
        );
        assert_eq!(
            spy.embedding_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        assert_eq!(
            spy.rerank_calls.load(std::sync::atomic::Ordering::SeqCst),
            usize::from(!fail_embedding)
        );
    }
}

#[tokio::test]
async fn candidate_reads_release_state_and_reject_changed_delivery_fences() {
    use crate::memory::store::items::{family::Selector, Confirmation};
    for change in ["snapshot", "corrected", "policy", "restore", "erase"] {
        let f = fixture().await;
        let selector = Selector::Item {
            id: f.record.id.clone(),
        };
        let preview = if change == "erase" {
            Some(
                f.store
                    .preview_erasure(&f.scope, &f.fence, selector.clone())
                    .await
                    .unwrap(),
            )
        } else {
            None
        };
        let mut selection = f
            .retrieval
            .selection_gate(&f.scope, &f.fence)
            .await
            .unwrap();
        let number = selection.snapshot;
        let rows = f
            .retrieval
            .candidates(&mut selection, &query(), None)
            .await
            .unwrap();
        let mut basis = super::super::store::Basis {
            snapshot: number,
            searched: number,
            vector: None,
            ranked: None,
        };
        assert_eq!(rows.len(), 1);
        // Check the candidate's state-row lock directly while selection is open.
        // The probe's implicit transaction releases its lock before the real writer.
        sqlx::query("SELECT 1 FROM memory_item_store_state WHERE binding_id=$1 FOR UPDATE NOWAIT")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .expect("candidate read blocked a state writer");
        match change {
            "snapshot" => {
                let mut writer = f
                    .store
                    .access(&f.scope, &f.fence, "memory.manage_content", true)
                    .await
                    .unwrap();
                writer.advance().await.unwrap();
                writer.commit().await.unwrap();
            }
            "corrected" => super::carried::correct(&f).await,
            "policy" => {
                sqlx::query("UPDATE memory_item_store_state SET mode='off',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1")
                    .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
            }
            "restore" => {
                sqlx::query(
                    "UPDATE memory_item_store_state SET restore_ready=false WHERE binding_id=$1",
                )
                .bind(f.scope.binding_id)
                .execute(&f.pool)
                .await
                .unwrap();
            }
            "erase" => {
                let p = preview.unwrap();
                f.store
                    .fence(
                        &f.scope,
                        &f.fence,
                        selector,
                        Confirmation {
                            preview_id: p.id,
                            digest: p.digest,
                        },
                        Uuid::new_v4(),
                        1,
                    )
                    .await
                    .unwrap();
            }
            _ => unreachable!(),
        }
        let finished = f
            .retrieval
            .selection_finish(selection, &f.scope, &f.fence)
            .await;
        if matches!(change, "snapshot" | "corrected") {
            // EX-295: only a changed candidate counts, not the moved number.
            let mut a = finished.unwrap();
            assert_ne!(a.snapshot, basis.snapshot);
            let same = f
                .retrieval
                .carries(&mut a, &query(), Purpose::Recall, &rows, &mut basis)
                .await
                .unwrap();
            assert_eq!(same, change == "snapshot");
            assert_eq!(basis.snapshot == a.snapshot, same);
            if same {
                // Delivered under the new number: the receipt names what the
                // search read, and the older number it was read under.
                let current = a.snapshot;
                let result = SelectionResult {
                    corrections: vec![],
                    selected: vec![Ranked {
                        id: f.record.id.clone(),
                        revision: f.record.revision,
                        candidate: false,
                        lexical: 0.0,
                        semantic: None,
                        rerank: None,
                        score: 0.0,
                    }],
                    omitted: vec![],
                    semantic: false,
                    degradation: None,
                    reranking: None,
                    automatic_gate: None,
                    deliberate_evidence: None,
                    jev: None,
                    searched: Some(number),
                    snapshot: Snapshot {
                        scope: f.scope.clone(),
                        query_digest: replay::query_digest(&query()).unwrap(),
                        configuration_revision: 0,
                        source_revision: current,
                        build: BUILD.into(),
                        model_space: None,
                        policy: f.fence.clone(),
                    },
                };
                let reply = f
                    .retrieval
                    .deliver(a, &query(), result, false, false, Purpose::Recall)
                    .await
                    .unwrap();
                assert_eq!(reply["snapshot"]["source_revision"], current);
                assert_eq!(reply["searched_source_revision"], number);
                let (revision, selection): (i64, Value) = sqlx::query_as(
                    "SELECT source_revision,selection FROM memory_retrieval_receipts WHERE binding_id=$1",
                )
                .bind(f.scope.binding_id)
                .fetch_one(&f.pool)
                .await
                .unwrap();
                assert_eq!(revision, current);
                let read: Vec<_> = selection
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| (r["id"].clone(), r["revision"].clone()))
                    .collect();
                assert_eq!(read, [(json!(f.record.id), json!(f.record.revision))]);
            }
        } else {
            assert!(
                finished.is_err(),
                "{change} must invalidate selected content"
            );
        }
        let receipts: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM memory_retrieval_receipts WHERE binding_id=$1",
        )
        .bind(f.scope.binding_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        // Nothing is written for a selection that did not go out.
        assert_eq!(receipts, i64::from(change == "snapshot"), "{change}");
    }
}

#[tokio::test]
async fn candidate_access_cannot_commit_and_revocation_wins_readmission() {
    let f = fixture().await;
    let selection = f
        .retrieval
        .selection_gate(&f.scope, &f.fence)
        .await
        .unwrap();
    assert_eq!(selection.commit().await.unwrap_err(), Error::Denied);
    let selection = f
        .retrieval
        .selection_gate(&f.scope, &f.fence)
        .await
        .unwrap();
    let (pool, grant) = (f.pool.clone(), f.grant);
    let mut revoke = tokio::spawn(async move {
        sqlx::query("UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE id=$1")
            .bind(grant)
            .execute(&pool)
            .await
            .unwrap();
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut revoke)
            .await
            .is_err()
    );
    assert!(f
        .retrieval
        .selection_finish(selection, &f.scope, &f.fence)
        .await
        .is_err());
    revoke.await.unwrap();
}
