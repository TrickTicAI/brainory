//! Opt-in matrix: production deadlines, invented corpora and condition-driven
//! delays. A nonmatching healthy control is a failed reproduction, never proof.
use super::*;
use timing::{Stage, TEST_STAGE};

pub(super) struct Model {
    pub(super) delay: &'static str,
    pub(super) virtual_time: bool,
}
impl Model {
    async fn stall(&self) {
        if self.virtual_time {
            tokio::time::advance(Duration::from_millis(STAGE_MS + 1)).await;
        }
        std::future::pending::<()>().await;
    }
}
#[async_trait::async_trait]
impl provider::Provider for Model {
    fn space(&self) -> ModelSpace {
        races::space()
    }
    fn cloud(&self) -> bool {
        false
    }
    async fn embed(&self, _: &str) -> std::result::Result<provider::Embedding, ()> {
        if self.delay == "embedding" {
            self.stall().await;
        }
        Ok(provider::Embedding {
            space: self.space(),
            vector: vec![1.0, 0.0],
        })
    }
    async fn rerank(
        &self,
        _: &str,
        docs: &[provider::Document],
    ) -> std::result::Result<Vec<(String, f32)>, ()> {
        if matches!(self.delay, "capacity" | "capacity_graph") {
            timing::mark(Stage::RerankProviderAdmission);
            timing::measure(timing::Detail::ProviderCapacity, self.stall()).await;
        }
        if matches!(self.delay, "rerank" | "rerank_graph" | "rerank_sql") {
            self.stall().await;
        }
        Ok(docs.iter().map(|d| (d.id.clone(), 12.0)).collect())
    }
}
async fn global(f: &Fixture) -> Fixture {
    let mut g = empty_fixture_with_pool(f.pool.clone()).await;
    g.scope = Scope {
        binding_id: g.scope.binding_id,
        scope_type: "global_user".into(),
        upstream_project_id: "fixture-global".into(),
        repository_id: None,
        ..f.scope.clone()
    };
    sqlx::query("UPDATE memory_facade_bindings SET account_id=$2,repository_id=NULL,scope_type='global_user',upstream_project_id='fixture-global' WHERE id=$1")
        .bind(g.scope.binding_id).bind(g.scope.tenant_id).execute(&g.pool).await.unwrap();
    sqlx::query("UPDATE memory_facade_grants SET actor_id=$2 WHERE id=$1")
        .bind(g.grant)
        .bind(g.scope.actor_id)
        .execute(&g.pool)
        .await
        .unwrap();
    let mut items = Vec::new();
    for n in 0..24 {
        let mut r = g.record.clone();
        r.id = format!("mem_global_latency_{n}");
        r.lineage_id = Uuid::new_v4();
        r.scope_type = "global_user".into();
        r.scope_id = "fixture-global".into();
        r.applicability = Applicability::OwnerPreference;
        let mut v = version(r);
        v.sources[0].id = format!("source-global-latency-{n}");
        items.push(v);
    }
    import(&g, items).await.unwrap();
    sqlx::query("INSERT INTO memory_retrieval_vectors(tenant_id,item_id,item_revision,model_space,embedding) SELECT tenant_id,id,revision,$2,ARRAY[1.0,0.0]::double precision[] FROM memory_item_versions WHERE binding_id=$1")
        .bind(g.scope.binding_id).bind(json!(races::space())).execute(&g.pool).await.unwrap();
    g
}
async fn prepare(f: &mut Fixture, delay: &'static str) {
    sqlx::query("INSERT INTO memory_retrieval_config(binding_id,model_space,provider_allowed) VALUES($1,$2,true)")
        .bind(f.scope.binding_id).bind(json!(races::space())).execute(&f.pool).await.unwrap();
    f.retrieval.provider = Some(Arc::new(Model {
        delay,
        virtual_time: false,
    }));
}

#[tokio::test]
#[ignore = "EX-111 opt-in concurrency/delay evidence; run through validation admission"]
async fn mem111_composed_concurrency_delay_matrix() {
    let mut summaries = Vec::new();
    for concurrency in [1, 4, 8] {
        for warm in [false, true] {
            for delay in [
                "none",
                "sql",
                "embedding",
                "capacity",
                "capacity_graph",
                "rerank",
                "graph",
                "hydration",
                "receipt",
                "commit",
                "rerank_graph",
                "rerank_sql",
            ] {
                let (_scratch, mut f) = latency::corpus(632, 613).await;
                // Sixteen legs plus a writer and observation settlement must be
                // able to acquire a pool connection; actual acquisition is timed.
                let pool = sqlx::postgres::PgPoolOptions::new()
                    .max_connections(32)
                    .connect_with((*f.pool.connect_options()).clone())
                    .await
                    .unwrap();
                f.pool = pool.clone();
                f.store = ItemStore::new(pool, AuthoritySelection::OwnedFixture);
                f.retrieval.store = f.store.clone();
                let mut g = global(&f).await;
                prepare(&mut f, delay).await;
                prepare(&mut g, delay).await;
                if warm {
                    for fixture in [&mut f, &mut g] {
                        let original = fixture.retrieval.provider.take();
                        fixture.retrieval.provider = Some(Arc::new(Model {
                            delay: "none",
                            virtual_time: false,
                        }));
                        fixture
                            .retrieval
                            .recall(&fixture.scope, &fixture.fence, query(), false)
                            .await
                            .unwrap();
                        fixture.retrieval.provider = original;
                    }
                }
                let observed_after: Option<OffsetDateTime> =
                    sqlx::query_scalar("SELECT max(created_at) FROM memory_recall_observations")
                        .fetch_one(&f.pool)
                        .await
                        .unwrap();
                let initial: i64 =
                    sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_receipts")
                        .fetch_one(&f.pool)
                        .await
                        .unwrap();
                let barrier = Arc::new(tokio::sync::Barrier::new(concurrency + 1));
                let f = Arc::new(f);
                let g = Arc::new(g);
                let mut tasks = Vec::new();
                for _ in 0..concurrency {
                    let (f, g, barrier) = (f.clone(), g.clone(), barrier.clone());
                    tasks.push(tokio::spawn(async move {
                        barrier.wait().await;
                        let leg = |fixture: Arc<Fixture>| async move {
                            let deliveries = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                            let hook = Arc::new(move |stage| {
                                let deliveries = deliveries.clone();
                                Box::pin(async move {
                                    if (matches!(delay, "sql" | "rerank_sql")
                                        && stage == Stage::CandidateSql)
                                        || (matches!(
                                            delay,
                                            "graph" | "rerank_graph" | "capacity_graph"
                                        ) && stage == Stage::DeliveryGraph)
                                        || (delay == "hydration"
                                            && stage == Stage::DeliveryHydration)
                                        || (delay == "receipt" && stage == Stage::DeliveryReceipt)
                                        || (delay == "commit"
                                            && stage == Stage::Delivery
                                            && deliveries
                                                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                                                > 0)
                                    {
                                        std::future::pending::<()>().await;
                                    }
                                })
                                    as std::pin::Pin<
                                        Box<dyn std::future::Future<Output = ()> + Send>,
                                    >
                            });
                            TEST_STAGE
                                .scope(
                                    hook,
                                    fixture.retrieval.recall(
                                        &fixture.scope,
                                        &fixture.fence,
                                        query(),
                                        false,
                                    ),
                                )
                                .await
                        };
                        let (project, global) = tokio::join!(leg(f), leg(g));
                        // Same all-or-nothing presentation rule as the client.
                        let delivered = project.is_ok() && global.is_ok();
                        (delivered, [project, global])
                    }));
                }
                barrier.wait().await;
                let mut writer = f
                    .store
                    .access(&f.scope, &f.fence, "memory.manage_content", true)
                    .await
                    .unwrap();
                sqlx::query("UPDATE memory_retrieval_vectors SET embedding=ARRAY[1.0,0.0]::double precision[] WHERE tenant_id=$1")
                    .bind(f.scope.tenant_id).execute(&mut *writer.tx).await.unwrap();
                writer.advance().await.unwrap();
                writer.commit().await.unwrap();
                let mut succeeded = 0;
                let mut degraded = 0;
                let mut composed = 0;
                for task in tasks {
                    let (delivered, legs) = task.await.unwrap();
                    composed += usize::from(delivered);
                    for reply in legs.into_iter().flatten() {
                        succeeded += 1;
                        degraded += usize::from(reply["degraded"] == true);
                    }
                }
                let receipts: i64 =
                    sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_receipts")
                        .fetch_one(&f.pool)
                        .await
                        .unwrap();
                assert_eq!(
                    receipts - initial,
                    succeeded as i64,
                    "failed leg committed a receipt"
                );
                let timings: Value = sqlx::query_scalar("SELECT jsonb_agg(jsonb_build_object('outcome',outcome,'failure',failure_class,'timing',timing) ORDER BY created_at) FROM memory_recall_observations WHERE $1::timestamptz IS NULL OR created_at>$1").bind(observed_after).fetch_one(&f.pool).await.unwrap();
                let mut summary = json!({"concurrency":concurrency,"warm":warm,"delay":delay,"successful_legs":succeeded,"degraded_legs":degraded,"composed":composed,"writer_completed":true});
                eprintln!("MEM111_MATRIX {summary}");
                assert!(timings.to_string().len() < 100_000);
                if delay == "none" {
                    assert_eq!(
                        composed, concurrency,
                        "healthy paired control failed: {summary}"
                    );
                }
                if !warm
                    && matches!(
                        delay,
                        "sql"
                            | "graph"
                            | "hydration"
                            | "receipt"
                            | "commit"
                            | "rerank_graph"
                            | "capacity_graph"
                            | "rerank_sql"
                    )
                {
                    assert_eq!(composed, 0, "delay did not reproduce failure: {summary}");
                }
                let mut stages = std::collections::BTreeMap::<String, (u64, f64, f64)>::new();
                let mut classes = std::collections::BTreeMap::<String, u64>::new();
                let mut cache_hits = 0;
                for observation in timings.as_array().unwrap() {
                    let class = format!(
                        "{}:{}:{}",
                        observation["outcome"].as_str().unwrap_or("unknown"),
                        observation["failure"].as_str().unwrap_or("none"),
                        observation["timing"]["last_stage"]
                            .as_str()
                            .unwrap_or("unknown")
                    );
                    *classes.entry(class).or_default() += 1;
                    cache_hits += observation["timing"]["detail"]["cache_hit_miss"]["selection"][0]
                        .as_u64()
                        .unwrap_or(0);
                    if let Some(values) = observation["timing"]["stages_ms"].as_object() {
                        for (stage, elapsed) in values {
                            let value = elapsed.as_f64().unwrap();
                            let entry = stages.entry(stage.clone()).or_default();
                            entry.0 += 1;
                            entry.1 += value;
                            entry.2 = entry.2.max(value);
                        }
                    }
                }
                summary["stages_count_sum_max_ms"] = json!(stages);
                summary["outcome_failure_last_stage"] = json!(classes);
                summary["selection_cache_hits"] = json!(cache_hits);
                summaries.push(summary);
            }
        }
    }
    latency::write_evidence("matrix.json", &json!(summaries));
    eprintln!("MEM111_MATRIX_SUMMARY cases={}", summaries.len());
}
