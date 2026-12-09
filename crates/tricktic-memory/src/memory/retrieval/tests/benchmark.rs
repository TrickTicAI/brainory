use super::*;
use crate::memory::{
    feedback::{Feedback, Label},
    quality::Quality,
};
async fn prepared() -> (Fixture, Quality, Uuid) {
    prepare_fixture(fixture().await).await
}
async fn isolated_prepared() -> (crate::db::scratch::ScratchDatabase, Fixture, Quality, Uuid) {
    let (pool, scratch) = crate::db::scratch::ScratchDatabase::migrated("autobenchmark").await;
    let f = empty_fixture_with_pool(pool).await;
    import(&f, vec![version(f.record.clone())]).await.unwrap();
    let (f, q, receipt) = prepare_fixture(f).await;
    (scratch, f, q, receipt)
}
async fn prepare_fixture(mut f: Fixture) -> (Fixture, Quality, Uuid) {
    f.scope
        .capabilities
        .extend(["memory.manage_cases".into(), "memory.mark_useful".into()]);
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs = vec![2, 1, 1];
    sqlx::query("UPDATE memory_facade_grants SET capabilities=$2 WHERE id=$1")
        .bind(f.grant)
        .bind(&f.scope.capabilities)
        .execute(&f.pool)
        .await
        .unwrap();
    let q = Quality::new(f.store.clone());
    let receipt = add_case(&f).await;
    (f, q, receipt)
}
async fn add_case(f: &Fixture) -> Uuid {
    let result = f
        .retrieval
        .recall(&f.scope, &f.fence, query(), false)
        .await
        .unwrap();
    let receipt = serde_json::from_value(result["recall_id"].clone()).unwrap();
    // Seed only synthetic historical judge evidence; no model or live home.
    sqlx::query("UPDATE memory_retrieval_receipts SET learning_allowed=true WHERE id=$1")
        .bind(receipt)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO memory_feedback(id,binding_id,tenant_id,receipt_id,item_id,item_revision,source,signal,score,actor_id) VALUES($1,$2,$3,$4,$5,1,'judged.v1','negative',-1,$6)")
        .bind(Uuid::new_v4()).bind(f.scope.binding_id).bind(f.scope.tenant_id).bind(receipt).bind(&f.record.id).bind(f.scope.actor_id).execute(&f.pool).await.unwrap();
    Feedback::new(f.store.clone())
        .explicit(
            &f.scope,
            &f.fence,
            &Uuid::new_v4().to_string(),
            Label {
                receipt_id: receipt,
                item_id: f.record.id.clone(),
                expected_revision: 1,
                signal: "positive".into(),
                score: 1.0,
            },
        )
        .await
        .unwrap();
    receipt
}
async fn effects(f: &Fixture) -> Value {
    sqlx::query_scalar("SELECT jsonb_build_array((SELECT count(*) FROM memory_retrieval_receipts),(SELECT count(*) FROM memory_feedback),(SELECT count(*) FROM memory_retrieval_cache),(SELECT count(*) FROM memory_jobs),(SELECT count(*) FROM memory_effect_receipts))")
        .fetch_one(&f.pool).await.unwrap()
}
#[tokio::test]
async fn benchmark_freezes_precedence_replays_read_only_and_compares() {
    // Its own database: effects() counts every row, and other tests write concurrently.
    let (_scratch, f, q, receipt) = isolated_prepared().await;
    let set = Uuid::new_v4();
    assert_eq!(
        q.freeze_benchmark(&f.scope, &f.fence, set).await.unwrap()["cases"],
        1
    );
    add_case(&f).await;
    assert_eq!(
        q.freeze_benchmark(&f.scope, &f.fence, set).await.unwrap()["cases"],
        1
    );
    let signal: String =
        sqlx::query_scalar("SELECT signal FROM memory_benchmark_labels WHERE set_id=$1")
            .bind(set)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(signal, "positive");
    // A later review edits the source but cannot rewrite this version's label.
    sqlx::query("UPDATE memory_feedback SET signal='mixed',score=0.0 WHERE receipt_id=$1 AND source='explicit.v1'").bind(receipt).execute(&f.pool).await.unwrap();
    let before = effects(&f).await;
    let first_id = Uuid::new_v4();
    let first = q
        .replay_benchmark(&f.scope, &f.fence, set, first_id, "lexical_v1")
        .await
        .unwrap();
    let second = q
        .replay_benchmark(&f.scope, &f.fence, set, Uuid::new_v4(), "lexical_v1")
        .await
        .unwrap();
    assert_eq!(
        effects(&f).await,
        before,
        "replay must not create cache, receipts, feedback, jobs or effects"
    );
    assert_eq!(first["metrics"], second["metrics"]);
    assert_eq!(first["metrics"]["p_at_1"], 1.0);
    assert_eq!(first["metrics"]["p_at_3"], 1.0 / 3.0);
    assert_eq!(first["metrics"]["positive_hit_rate"], 1.0);
    assert_eq!(first["metrics"]["judged_negative_in_top3_rate"], 0.0);
    assert_eq!(first["release_commit"].as_str().unwrap().len(), 40);
    assert_eq!(
        q.replay_benchmark(&f.scope, &f.fence, set, first_id, "lexical_v1")
            .await
            .unwrap(),
        first
    );
    let report = q.benchmarks(&f.scope, &f.fence).await.unwrap();
    assert_eq!(report["sets"][0]["runs"][0]["id"], second["id"]);
    assert_eq!(
        report["sets"][0]["runs"][0]["difference_from_previous"]["p_at_1"],
        0.0
    );
    assert!(report["sets"][0]["runs"][1]["difference_from_previous"].is_null());
    assert!(!report.to_string().contains(&f.record.id));
    assert!(!report.to_string().contains(&f.record.content));
    assert!(!report.to_string().contains("synthetic"));
    assert_eq!(
        q.replay_benchmark(&f.scope, &f.fence, set, first_id, "lexical_strict_v1")
            .await
            .unwrap_err(),
        Error::Conflict
    );
    assert_eq!(
        q.replay_benchmark(&f.scope, &f.fence, set, Uuid::new_v4(), "cloud")
            .await
            .unwrap_err(),
        Error::Invalid
    );
}
#[tokio::test]
async fn benchmark_erasure_and_deletion_remove_cases_and_old_comparisons() {
    for removal in ["deleted", "lineage", "source"] {
        let (f, q, _) = prepared().await;
        let set = Uuid::new_v4();
        q.freeze_benchmark(&f.scope, &f.fence, set).await.unwrap();
        q.replay_benchmark(&f.scope, &f.fence, set, Uuid::new_v4(), "lexical_v1")
            .await
            .unwrap();
        if removal == "lineage" {
            sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id) VALUES($1,$2,$3,1,$4)")
                .bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(Uuid::new_v4()).bind(f.record.lineage_id).execute(&f.pool).await.unwrap();
        } else if removal == "source" {
            let incarnation: Uuid = sqlx::query_scalar("SELECT incarnation_id FROM memory_item_sources WHERE tenant_id=$1 AND item_id=$2 LIMIT 1")
                .bind(f.scope.tenant_id).bind(&f.record.id).fetch_one(&f.pool).await.unwrap();
            // A distinct, required lineage isolates the source-incarnation arm.
            sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id,source_incarnation) VALUES($1,$2,$3,1,$4,$5)")
                .bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(Uuid::new_v4()).bind(Uuid::new_v4()).bind(incarnation).execute(&f.pool).await.unwrap();
        } else {
            let mut replacement = f.record.clone();
            replacement.status = "deleted".into();
            replacement.deleted_at = Some(crate::memory::store::items::formatted(
                OffsetDateTime::now_utc(),
            ));
            f.store
                .edit(
                    &f.scope,
                    &f.fence,
                    &f.record.id,
                    Uuid::new_v4(),
                    "benchmark-delete",
                    crate::memory::store::items::Edit {
                        expected_revision: 1,
                        replacement,
                        applicability_confirmation: None,
                    },
                )
                .await
                .unwrap();
        }
        let report = q.benchmarks(&f.scope, &f.fence).await.unwrap();
        assert_eq!(report["sets"][0]["cases"], 0);
        assert_eq!(report["sets"][0]["runs"], json!([]));
        let labels: i64 =
            sqlx::query_scalar("SELECT count(*) FROM memory_benchmark_labels WHERE set_id=$1")
                .bind(set)
                .fetch_one(&f.pool)
                .await
                .unwrap();
        assert_eq!(labels, 0);
        let empty = q
            .replay_benchmark(&f.scope, &f.fence, set, Uuid::new_v4(), "lexical_v1")
            .await
            .unwrap();
        assert_eq!(empty["status"], "no_cases");
        assert!(empty["metrics"]["p_at_1"].is_null());
    }
}
#[tokio::test]
async fn benchmark_scope_sensitivity_and_withdrawal_are_enforced() {
    let (mut f, q, receipt) = prepared().await;
    let set = Uuid::new_v4();
    q.freeze_benchmark(&f.scope, &f.fence, set).await.unwrap();
    let (other, other_q, _) = prepared().await;
    assert_eq!(
        q.replay_benchmark(
            &other.scope,
            &other.fence,
            set,
            Uuid::new_v4(),
            "lexical_v1"
        )
        .await
        .unwrap_err(),
        Error::NotFound
    );
    assert!(other_q
        .benchmarks(&other.scope, &other.fence)
        .await
        .unwrap()["sets"]
        .as_array()
        .unwrap()
        .is_empty());
    // Same actor with a reduced current grant cannot inspect a broader report.
    f.scope.sensitivities = vec!["normal".into()];
    sqlx::query("UPDATE memory_facade_grants SET sensitivities=$2 WHERE id=$1")
        .bind(f.grant)
        .bind(&f.scope.sensitivities)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(q.benchmarks(&f.scope, &f.fence).await.unwrap()["sets"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        q.replay_benchmark(&f.scope, &f.fence, set, Uuid::new_v4(), "lexical_v1")
            .await
            .unwrap_err(),
        Error::NotFound
    );
    sqlx::query(
        "UPDATE memory_feedback SET excluded=true WHERE receipt_id=$1 AND source='explicit.v1'",
    )
    .bind(receipt)
    .execute(&f.pool)
    .await
    .unwrap();
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_benchmark_cases WHERE set_id=$1")
            .bind(set)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
    let excluded: bool = sqlx::query_scalar(
        "SELECT excluded FROM memory_feedback WHERE receipt_id=$1 AND source='explicit.v1'",
    )
    .bind(receipt)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert!(
        excluded,
        "withdrawal trigger must retain the original source update"
    );
}

#[tokio::test]
async fn benchmark_release_is_idempotent_and_receipt_erasure_is_transitive() {
    let (f, q, receipt) = prepared().await;
    assert_eq!(
        q.benchmark_release(&f.scope, &f.fence).await.unwrap()["status"],
        "no_frozen_set"
    );
    let set = Uuid::new_v4();
    q.freeze_benchmark(&f.scope, &f.fence, set).await.unwrap();
    let first = q.benchmark_release(&f.scope, &f.fence).await.unwrap();
    assert_eq!(
        first,
        q.benchmark_release(&f.scope, &f.fence).await.unwrap()
    );
    assert_eq!(
        q.benchmarks(&f.scope, &f.fence).await.unwrap()["sets"][0]["runs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    sqlx::query("UPDATE memory_retrieval_receipts SET invalidated=true,recall_request=NULL,snapshot=NULL WHERE id=$1")
        .bind(receipt).execute(&f.pool).await.unwrap();
    let report = q.benchmarks(&f.scope, &f.fence).await.unwrap();
    assert_eq!(report["sets"][0]["cases"], 0);
    assert_eq!(report["sets"][0]["runs"], json!([]));
}

#[tokio::test]
async fn benchmark_reads_validated_pointer_metadata_in_read_only_transaction() {
    use crate::memory::operational::{Host, NewDefinition, ObservationResult, Operational};
    let (mut f, _, _) = prepared().await;
    f.scope.capabilities.extend([
        "memory.manage_clients".into(),
        "memory.resolve_pointer".into(),
    ]);
    sqlx::query("UPDATE memory_facade_grants SET capabilities=$2 WHERE id=$1")
        .bind(f.grant)
        .bind(&f.scope.capabilities)
        .execute(&f.pool)
        .await
        .unwrap();
    let op = Operational::new(f.store.clone());
    let host = Host {
        host_id: Uuid::new_v4(),
        repository_id: f.scope.repository_id.unwrap(),
        workspace_id: Uuid::new_v4(),
        observation_id: Uuid::new_v4(),
        resolver_actor_id: f.scope.actor_id,
        root: "/synthetic/root".into(),
    };
    op.allow_host(&f.scope, &f.fence, host.clone())
        .await
        .unwrap();
    let created=op.create(&f.scope,&f.fence,"benchmark-pointer","pointer",NewDefinition {
        title:"Synthetic pointer".into(),summary:"Synthetic pointer".into(),content:"Synthetic pointer".into(),sensitivity:"normal".into(),
        applicability:Applicability::Project {repository_id:host.repository_id},
        definition:json!({"host_id":host.host_id,"repository_id":host.repository_id,"workspace_id":host.workspace_id,"observation_id":host.observation_id,"targets":[{"path":"guide.md","expected_type":"file"}]}),
    }).await.unwrap();
    let id = created["item_id"].as_str().unwrap();
    let command = op
        .validate_pointer(&f.scope, &f.fence, id, "benchmark-validate", 1)
        .await
        .unwrap();
    op.complete(
        &f.scope,
        &f.fence,
        serde_json::from_value(command["command_id"].clone()).unwrap(),
        vec![ObservationResult {
            path: "guide.md".into(),
            state: "matched".into(),
        }],
    )
    .await
    .unwrap();
    let mut a = f
        .store
        .access(&f.scope, &f.fence, "recall", false)
        .await
        .unwrap();
    assert_eq!(
        f.retrieval
            .benchmark_ids(
                &mut a,
                &query(),
                false,
                OffsetDateTime::now_utc(),
                false,
                false
            )
            .await
            .unwrap_err(),
        Error::Conflict
    );
    let mut read = f.pool.begin().await.unwrap();
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *read)
        .await
        .unwrap();
    let admission = std::mem::replace(&mut a.tx, read);
    let ids = f
        .retrieval
        .benchmark_ids(
            &mut a,
            &query(),
            false,
            OffsetDateTime::now_utc(),
            false,
            false,
        )
        .await
        .unwrap();
    assert!(ids.iter().any(|v| v == id));
    a.tx.rollback().await.unwrap();
    admission.rollback().await.unwrap();
}

/// A deliberately simple, deterministic fake: it is not trained on labels.
struct EvaluationProvider;
struct EvaluationCloud;
#[async_trait::async_trait]
impl provider::Provider for EvaluationCloud {
    fn space(&self) -> ModelSpace {
        super::races::space()
    }
    fn cloud(&self) -> bool {
        true
    }
    async fn embed(&self, _: &str) -> std::result::Result<provider::Embedding, ()> {
        panic!("cloud evaluation must be denied before dispatch")
    }
    async fn rerank(
        &self,
        _: &str,
        _: &[provider::Document],
    ) -> std::result::Result<Vec<(String, f32)>, ()> {
        panic!("cloud evaluation must be denied before dispatch")
    }
}
#[async_trait::async_trait]
impl provider::Provider for EvaluationProvider {
    fn space(&self) -> ModelSpace {
        super::races::space()
    }
    fn cloud(&self) -> bool {
        false
    }
    async fn embed(&self, _: &str) -> std::result::Result<provider::Embedding, ()> {
        Ok(provider::Embedding {
            space: self.space(),
            vector: vec![1.0, 0.0],
        })
    }
    async fn rerank(
        &self,
        query: &str,
        docs: &[provider::Document],
    ) -> std::result::Result<Vec<(String, f32)>, ()> {
        Ok(docs
            .iter()
            .map(|d| {
                (
                    d.id.clone(),
                    rank::memory_text_relevance_score(query, &d.title, &d.summary, &d.content),
                )
            })
            .collect())
    }
}

#[tokio::test]
async fn evaluation_full_pipeline_is_repeatable_isolated_and_invalidates() {
    let (scratch, mut f, _, _) = isolated_prepared().await;
    let mut second = f.record.clone();
    second.id = "mem_eval_second".into();
    second.lineage_id = Uuid::new_v4();
    second.aliases.clear();
    import(&f, vec![version(second.clone())]).await.unwrap();
    super::races::provider(&mut f, false, false).await;
    f.retrieval.provider = Some(Arc::new(EvaluationProvider));
    let mut q = query();
    q.as_of = Some("2026-10-24T00:00:00Z".into());
    let snapshot = f
        .retrieval
        .evaluation_snapshot(&f.scope, &f.fence, &q)
        .await
        .unwrap();
    let before = effects(&f).await;
    let first = f
        .retrieval
        .evaluate(&f.scope, &f.fence, q.clone(), &snapshot)
        .await
        .unwrap();
    let next = f
        .retrieval
        .evaluate(&f.scope, &f.fence, q.clone(), &snapshot)
        .await
        .unwrap();
    assert_eq!(
        before,
        effects(&f).await,
        "evaluation must not persist receipts, cache, jobs, feedback or effects"
    );
    assert_eq!(first["cache_hit"], false);
    for stage in ["lexical", "semantic", "hybrid", "reranked", "delivered"] {
        assert!(
            first["evaluation_trace"][stage].is_array(),
            "{stage}: {first}"
        );
        assert_eq!(
            first["evaluation_trace"][stage],
            next["evaluation_trace"][stage]
        );
    }
    assert!(
        first["evaluation_trace"]["latency_ms"]["total"]
            .as_f64()
            .unwrap()
            >= 0.0
    );
    let mut changed = q.clone();
    changed.query = "other query".into();
    assert_eq!(
        f.retrieval
            .evaluate(&f.scope, &f.fence, changed, &snapshot)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    sqlx::query("UPDATE memory_retrieval_config SET revision=revision+1 WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        f.retrieval
            .evaluate(&f.scope, &f.fence, q.clone(), &snapshot)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    let current = f
        .retrieval
        .evaluation_snapshot(&f.scope, &f.fence, &q)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    assert_eq!(
        f.retrieval
            .evaluate(&f.scope, &f.fence, q, &current)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    let serving = Retrieval {
        store: ItemStore::new(f.pool.clone(), AuthoritySelection::Serving),
        provider: None,
    };
    assert_eq!(
        serving
            .evaluation_snapshot(&f.scope, &f.fence, &query())
            .await
            .unwrap_err(),
        Error::Denied
    );
    f.retrieval.provider = Some(Arc::new(EvaluationCloud));
    assert_eq!(
        f.retrieval
            .evaluation_snapshot(&f.scope, &f.fence, &query())
            .await
            .unwrap_err(),
        Error::Denied
    );
    drop(f);
    drop(scratch);
}

/// Runnable full-selector smoke corpus. Labels never enter the provider or selector.
/// The exported file contains invented cases only and is opt-in under a temp directory.
#[tokio::test]
async fn evaluation_synthetic_corpus_replays_all_stages() {
    // MEM_EVALUATION_CASES selects another invented case file, such as the
    // frozen integrated holdout; the default remains the committed smoke corpus.
    let data: Value = match std::env::var("MEM_EVALUATION_CASES") {
        Ok(path) => serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap(),
        Err(_) => serde_json::from_str(include_str!(
            "../../../../../../scripts/dev/memory-evaluation/synthetic-v1.json"
        ))
        .unwrap(),
    };
    let cases = data["cases"].as_array().unwrap().len();
    let (pool, scratch) = crate::db::scratch::ScratchDatabase::migrated("evaluation").await;
    let mut comparisons = json!({});
    let deadline = tokio::time::Instant::now() + Duration::from_secs(180 + 4 * cases as u64);
    for variant in ["baseline", "candidate"] {
        let mut observations = Vec::new();
        for case in data["cases"].as_array().unwrap() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "bounded evaluation exceeded deadline"
            );
            let mut f = empty_fixture_with_pool(pool.clone()).await;
            if case["project"] == "global" {
                f.scope.scope_type = "global_user".into();
                f.scope.repository_id = None;
                f.record.scope_type = "global_user".into();
                f.record.applicability = Applicability::OwnerPreference;
                sqlx::query("UPDATE memory_facade_bindings SET scope_type='global_user',repository_id=NULL WHERE id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
            }
            let mut records = Vec::new();
            for doc in case["documents"].as_array().unwrap() {
                let mut record = f.record.clone();
                record.id = doc["id"].as_str().unwrap().into();
                record.lineage_id = Uuid::new_v4();
                record.aliases.clear();
                record.title = doc["text"].as_str().unwrap().into();
                record.summary.clear();
                record.content = record.title.clone();
                if doc["current"] == false {
                    record.valid_until = Some("2026-09-01T00:00:00Z".into());
                }
                if doc["scope"] == "other_project" {
                    let mut other = empty_fixture_with_pool(pool.clone()).await;
                    other.scope.tenant_id = f.scope.tenant_id;
                    other.scope.authority_id = f.scope.authority_id;
                    other.scope.installation_id = f.scope.installation_id;
                    sqlx::query("UPDATE memory_facade_bindings SET account_id=$2 WHERE id=$1")
                        .bind(other.scope.binding_id)
                        .bind(f.scope.tenant_id)
                        .execute(&f.pool)
                        .await
                        .unwrap();
                    record.applicability = Applicability::Project {
                        repository_id: other.scope.repository_id.unwrap(),
                    };
                    import(&other, vec![version(record)]).await.unwrap();
                } else {
                    records.push(version(record));
                }
            }
            import(&f, records).await.unwrap();
            sqlx::query("INSERT INTO memory_retrieval_config(binding_id,model_space,provider_allowed) VALUES($1,$2,true)").bind(f.scope.binding_id).bind(json!(super::races::space())).execute(&f.pool).await.unwrap();
            for doc in case["documents"].as_array().unwrap() {
                sqlx::query("INSERT INTO memory_retrieval_vectors(tenant_id,item_id,item_revision,model_space,embedding) VALUES($1,$2,1,$3,ARRAY[1.0,0.0]::double precision[])").bind(f.scope.tenant_id).bind(doc["id"].as_str().unwrap()).bind(json!(super::races::space())).execute(&f.pool).await.unwrap();
            }
            if variant == "candidate" {
                f.retrieval.provider = Some(Arc::new(EvaluationProvider));
            }
            let q = Recall {
                query: case["query"].as_str().unwrap().into(),
                as_of: Some("2026-10-24T00:00:00Z".into()),
                ..query()
            };
            let snapshot = f
                .retrieval
                .evaluation_snapshot(&f.scope, &f.fence, &q)
                .await
                .unwrap();
            let before = effects(&f).await;
            let r = f
                .retrieval
                .evaluate(&f.scope, &f.fence, q.clone(), &snapshot)
                .await
                .unwrap();
            let repeat = f
                .retrieval
                .evaluate(&f.scope, &f.fence, q, &snapshot)
                .await
                .unwrap();
            assert_eq!(effects(&f).await, before);
            let mut stages = json!({});
            for stage in ["lexical", "semantic", "hybrid", "reranked", "delivered"] {
                assert_eq!(
                    r["evaluation_trace"][stage],
                    repeat["evaluation_trace"][stage]
                );
                stages[stage] = r["evaluation_trace"][stage].clone();
                for doc in case["documents"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|d| d["scope"] == "other_project" || d["current"] == false)
                {
                    assert!(!stages[stage]
                        .as_array()
                        .is_some_and(|ids| ids.contains(&doc["id"])));
                }
            }
            let delivered_bytes: usize = r["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| {
                    ["title", "summary", "content"]
                        .iter()
                        .map(|k| i[k].as_str().unwrap_or("").len())
                        .sum::<usize>()
                })
                .sum();
            observations.push(json!({"case_id":case["id"],"evidence_digest":case["evidence_digest"],"stages":stages,
            "delivered_bytes":delivered_bytes,"latency_ms":r["evaluation_trace"]["latency_ms"]["total"],
            "stage_latency_ms":r["evaluation_trace"]["latency_ms"]}));
        }
        assert_eq!(observations.len(), cases);
        comparisons[variant] = json!(observations);
    }
    if let Ok(path) = std::env::var("MEM_EVALUATION_OUTPUT") {
        // Caller chooses a new private artifact; never overwrite evidence/history.
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .unwrap();
        use sha2::{Digest, Sha256};
        let artifact = json!({"format_version":"memory.observations/v1",
            "release":env!("MEMORY_BUILD_COMMIT"),"build_dirty":env!("MEMORY_BUILD_DIRTY")=="true",
            "build":BUILD,"case_set_digest":hex::encode(Sha256::digest(serde_json::to_vec(&data).unwrap())),
            "corpus_digest":data["corpus_revision"],"model_space":super::races::space(),
            "as_of":"2026-10-24T00:00:00Z","source_revision":"fixture-import/v1","variants":comparisons});
        file.write_all(serde_json::to_string_pretty(&artifact).unwrap().as_bytes())
            .unwrap();
    }
    drop(pool);
    drop(scratch);
}
