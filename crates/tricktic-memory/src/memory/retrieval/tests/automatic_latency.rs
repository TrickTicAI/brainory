use super::*;

#[tokio::test]
async fn mem111_automatic_delay_classes_keep_degradation_and_fixed_stage_budgets() {
    let mut f = fixture().await;
    races::provider(&mut f, false, false).await;
    let mut second = f.record.clone();
    second.id = "mem_second_latency".into();
    second.lineage_id = Uuid::new_v4();
    let mut v = version(second);
    v.sources[0].id = "second-latency-source".into();
    import(&f, vec![v]).await.unwrap();
    let _clock = timing::test_clock::pause().await;
    let mut evidence = Vec::new();
    // Recreate the observed classes, not an estimated organic incident rate.
    for delay in [
        "rerank",
        "rerank",
        "rerank",
        "rerank",
        "rerank",
        "rerank",
        "rerank",
        "rerank",
        "capacity",
        "capacity",
        "capacity",
        "embedding",
    ] {
        f.retrieval.provider = Some(Arc::new(concurrent_latency::Model {
            delay,
            virtual_time: true,
        }));
        let reply = f
            .retrieval
            .recall(&f.scope, &f.fence, query(), true)
            .await
            .unwrap();
        assert_eq!(reply["degraded"], true);
        assert_eq!(reply["degradation"]["reason"], "latency_budget_exceeded");
        assert_eq!(
            reply["cache_hit"], false,
            "transient failure cached across boundaries"
        );
        let timing: Value = sqlx::query_scalar("SELECT timing FROM memory_recall_observations WHERE binding_id=$1 ORDER BY created_at DESC LIMIT 1")
            .bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
        let stage = match delay {
            "rerank" => "rerank_dispatch",
            "capacity" => "rerank_provider_admission",
            _ => "embedding_dispatch",
        };
        assert_eq!(timing["stage_timeouts"][stage], 1, "{timing}");
        assert_eq!(timing["deadline_exhausted"], false);
        assert_eq!(timing["attempts"], 1);
        assert!(reply["degradation"]["budget_ms"].as_u64().unwrap() <= STAGE_MS);
        evidence.push(json!({"delay":delay,"timing":timing}));
    }
    latency::write_evidence("automatic-virtual-time.json", &json!(evidence));
}

#[tokio::test]
async fn mem226_slow_lookup_returns_the_full_selection_on_each_surface() {
    for (automatic, elapsed_ms) in [(true, 12_000), (false, 24_000)] {
        let mut f = fixture().await;
        races::provider(&mut f, false, false).await;
        let hook = Arc::new(move |stage| {
            Box::pin(async move {
                if stage == timing::Stage::CandidateSql {
                    tokio::time::advance(Duration::from_millis(elapsed_ms)).await;
                }
            }) as std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
        });
        let _clock = timing::test_clock::pause().await;
        let reply = timing::TEST_STAGE
            .scope(
                hook,
                f.retrieval.recall(&f.scope, &f.fence, query(), automatic),
            )
            .await
            .unwrap();
        tokio::time::resume();
        assert_eq!(reply["degraded"], false);
        assert_eq!(reply["semantic_available"], true);
        let outcome: String = sqlx::query_scalar(
            "SELECT outcome FROM memory_recall_observations WHERE binding_id=$1",
        )
        .bind(f.scope.binding_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        assert_eq!(outcome, "succeeded");
    }
}
