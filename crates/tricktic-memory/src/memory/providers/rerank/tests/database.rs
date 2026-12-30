use super::{fixture::*, *};
use memory_protocol::memory::jobs::Purpose;
use std::sync::atomic::Ordering;

#[tokio::test]
async fn mem111_provider_serialization_is_distinct_from_dispatch_and_expired_readmission() {
    let (_scratch, f) = Fixture::isolated_candidates(2).await;
    f.configure().await;
    let retrieval = f.retrieval();
    let mut lock = f.pool.begin().await.unwrap();
    // EX-187: lookups serialize on their own admission lock.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,24024))")
        .bind(crate::memory::providers::registry::admission_lock(
            f.scope.tenant_id,
            true,
        ))
        .execute(&mut *lock)
        .await
        .unwrap();
    let q = memory_protocol::memory::retrieval::Recall {
        query: "Synthetic deploy".into(),
        ..Default::default()
    };
    let reply = retrieval
        .recall(&f.scope, &f.fence, q.clone(), false)
        .await
        .unwrap();
    lock.rollback().await.unwrap();
    assert_eq!(reply["degraded"], true);
    let timing: Value =
        sqlx::query_scalar("SELECT timing FROM memory_recall_observations WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(
        timing["detail"]["spans_ms_cancelled"]["provider_serialization"][1],
        1
    );
    assert_eq!(timing["stage_timeouts"]["rerank_provider_admission"], 1);
    // Dispatch leaves an accounting reserve inside the original deadline.
    // Readmission may now complete in that reserve, or expire before starting;
    // a polled timeout and an unpolled expiry must never both be counted.
    let expired = timing["expired_before_start"]["rerank_readmission"]
        .as_u64()
        .unwrap_or(0);
    let timed_out = timing["stage_timeouts"]["rerank_readmission"]
        .as_u64()
        .unwrap_or(0);
    assert!(expired + timed_out <= 1);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 0);
    let usage: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_provider_usage WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(usage, 0, "lock timeout must not create a dispatch");
    // Remove only the hypothesized lock; expiry removes cached degradation so
    // the paired request performs the same provider and delivery work.
    sqlx::query("DELETE FROM memory_retrieval_cache WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    let healthy = retrieval
        .recall(&f.scope, &f.fence, q, false)
        .await
        .unwrap();
    assert_eq!(healthy["reranking"]["applied"], true);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn mem187_background_admission_does_not_hold_a_lookup() {
    // After a start the worker admits its catch-up burst one call after the
    // other under the background lock. A lookup is admitted meanwhile.
    let (_scratch, f) = Fixture::isolated_candidates(2).await;
    f.configure().await;
    let retrieval = f.retrieval();
    let mut lock = f.pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,24024))")
        .bind(crate::memory::providers::registry::admission_lock(
            f.scope.tenant_id,
            false,
        ))
        .execute(&mut *lock)
        .await
        .unwrap();
    let q = memory_protocol::memory::retrieval::Recall {
        query: "Synthetic deploy".into(),
        ..Default::default()
    };
    let reply = retrieval
        .recall(&f.scope, &f.fence, q, false)
        .await
        .unwrap();
    lock.rollback().await.unwrap();
    assert_eq!(reply["reranking"]["applied"], true);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn mem111_transient_dispatch_failure_does_not_poison_next_lookup_cache() {
    let (_scratch, f) = Fixture::isolated_candidates(2).await;
    f.configure().await;
    let retrieval = f.retrieval();
    let q = memory_protocol::memory::retrieval::Recall {
        query: "Synthetic deploy".into(),
        ..Default::default()
    };
    f.fake.behavior.store(6, Ordering::SeqCst);
    let failed = retrieval
        .recall(&f.scope, &f.fence, q.clone(), false)
        .await
        .unwrap();
    assert_eq!(failed["reranking"]["applied"], false);
    assert_eq!(f.fake.cancelled.load(Ordering::SeqCst), 1);
    f.fake.behavior.store(0, Ordering::SeqCst);
    let healthy = retrieval
        .recall(&f.scope, &f.fence, q, false)
        .await
        .unwrap();
    assert_eq!(
        healthy["reranking"]["applied"], true,
        "recovered provider was hidden behind cached failure"
    );
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 2);
    let states: Vec<String> = sqlx::query_scalar(
        "SELECT state FROM memory_provider_usage WHERE binding_id=$1 ORDER BY created_at",
    )
    .bind(f.scope.binding_id)
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(states, ["failed", "succeeded"]);
}

#[tokio::test]
async fn rerank_database_wait_respects_stage_deadline_before_dispatch() {
    let (_scratch, f) = Fixture::isolated_candidates(2).await;
    f.configure().await;
    let mut writer = f.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE memory_rerank_calibrations IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *writer)
        .await
        .unwrap();
    let candidates = f
        .records
        .iter()
        .map(|r| (r.id.clone(), r.revision))
        .collect::<Vec<_>>();
    let q = memory_protocol::memory::retrieval::Recall {
        query: "Synthetic deploy".into(),
        ..Default::default()
    };
    // The lock is held until the call returns: no sleep or release race can
    // turn an unbounded database wait into a false pass. The outer timer is a
    // test watchdog, deliberately much larger than the requested stage budget.
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        f.service.rank_bounded(
            &f.scope,
            &f.fence,
            &q,
            &candidates,
            Purpose::Recall,
            Budget::for_lookup(250, false),
        ),
    )
    .await;
    writer.rollback().await.unwrap();
    assert!(
        matches!(result, Ok(Err(Error::Timeout))),
        "rerank database admission escaped its stage deadline"
    );
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 0);
    let receipts: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_provider_usage WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(
        receipts, 0,
        "pre-dispatch timeout must not invent a paid call"
    );
}

#[tokio::test]
async fn stage_diagnostics_explain_database_contention_and_preserve_deliberate_fallback() {
    let (_scratch, f) = Fixture::isolated_candidates(64).await;
    f.configure().await;
    let mut writer = f.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE memory_rerank_calibrations IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *writer)
        .await
        .unwrap();
    let retrieval = f.retrieval();
    let q = memory_protocol::memory::retrieval::Recall {
        query: "Synthetic deploy".into(),
        ..Default::default()
    };
    let result = retrieval.recall(&f.scope, &f.fence, q, false).await;
    writer.rollback().await.unwrap();
    let reply = result.expect("bounded rerank preparation must leave time for deliberate fallback");
    assert_eq!(reply["degraded"], true);
    assert_eq!(reply["reranking"]["applied"], false);
    assert!(!reply["items"].as_array().unwrap().is_empty());
    let (outcome, timing, finished): (Option<String>, Option<Value>, bool) =
        sqlx::query_as("SELECT outcome,timing,finished_at IS NOT NULL FROM memory_recall_observations WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    // observe_end deliberately gives its best-effort write only 100 ms. Host
    // load may leave the attempt pending; it must never record false success.
    // The delivered fallback above remains required regardless of telemetry.
    if let Some(outcome) = outcome {
        assert_eq!(outcome, "degraded");
        assert!(finished);
        let timing = timing.expect("completed observation has diagnostics");
        assert_eq!(timing["deadline_exhausted"], false);
        assert_eq!(timing["stage_timeouts"]["rerank_selection"], 1);
        assert_eq!(timing["last_stage"], "delivery");
        assert_eq!(timing["attempts"], 1);
        eprintln!("MEM86_CONTENTION_TIMING {timing}");
    } else {
        assert!(!finished, "pending observation cannot claim completion");
        assert!(
            timing.is_none(),
            "pending observation has no final diagnostics"
        );
    }
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn optional_absence_scoped_admission_calibration_and_malformed_fallback() {
    let f = Fixture::new().await;
    let absent = f.rank(Purpose::Recall).await.unwrap();
    assert!(absent.scores.is_empty());
    assert_eq!(absent.report["active"], "deterministic");
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 0);
    let status = f.ok("GET", "/status", 0, Value::Null).await;
    assert_eq!(status["learned"]["optional"], true);
    f.configure().await;
    let ranked = f.rank(Purpose::Replay).await.unwrap();
    assert_eq!(ranked.report["active"], "memory.rerank");
    assert_eq!(ranked.report["score_policy"], "order_only_uncalibrated");
    let observations = [(true, 0.21), (true, 0.23), (false, 0.09), (false, 0.1)]
        .into_iter()
        .enumerate()
        .map(|(i, (expected, score))| CalibrationObservation {
            case_id: format!("case-{i}"),
            expected,
            score,
            latency_ms: 20,
        })
        .collect();
    f.ok(
        "POST",
        "/calibrations",
        0,
        json!(CalibrationRequest {
            model: local_model(false),
            fixture_sha256: "c".repeat(64),
            fixture_revision: "frozen-low-space".into(),
            observations
        }),
    )
    .await;
    assert_eq!(f.rank(Purpose::Recall).await.unwrap().threshold, Some(0.21));
    f.fake.behavior.store(5, Ordering::SeqCst);
    assert!(f.rank(Purpose::Recall).await.unwrap().scores.is_empty());
    let failed:(String,Value)=sqlx::query_as("SELECT state,cost FROM memory_provider_usage WHERE binding_id=$1 ORDER BY created_at DESC LIMIT 1")
        .bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
    assert_eq!(failed.0, "failed");
    assert_eq!(failed.1["source"], "observed");
    let calls = f.fake.calls.load(Ordering::SeqCst);
    let mut wrong = f.scope.clone();
    wrong.actor_id = Uuid::new_v4();
    assert!(f
        .service
        .rank(
            &wrong,
            &f.fence,
            &Default::default(),
            &[(f.records[0].id.clone(), 1)],
            Purpose::Recall
        )
        .await
        .is_err());
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls);
    let mut policy: Value =
        sqlx::query_scalar("SELECT policy FROM memory_provider_policies WHERE scope_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    policy["sensitivities"] = json!(["internal"]);
    sqlx::query("UPDATE memory_provider_policies SET policy=$2 WHERE scope_id=$1")
        .bind(f.scope.binding_id)
        .bind(policy)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(f.rank(Purpose::Recall).await.unwrap().scores.is_empty());
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls);
}
#[tokio::test]
async fn export_preserves_query_gap_and_rejects_retired_labels_and_foreign_sources() {
    let f = Fixture::new().await;
    let mut samples = f.samples(2);
    samples["samples"][0]["query"] = Value::Null;
    let req = f.request("POST", "/training-exports", 0, samples);
    let first = f.service.dispatch(req.clone()).await;
    assert_eq!(first.status, 200);
    assert_eq!(f.service.dispatch(req).await.receipt_id, first.receipt_id);
    assert_eq!(first.body["manifest"]["training_ready"], false);
    let export_id = first.body["id"].as_str().unwrap();
    let data = f
        .ok(
            "GET",
            &format!("/training-exports/{export_id}"),
            0,
            Value::Null,
        )
        .await;
    assert!(data["rows"][0]["query"].is_null());
    assert_eq!(data["rows"][0]["query_available"], false);
    assert!(!data["rows"][0]["sources"].as_array().unwrap().is_empty());
    for (key, value) in [
        ("label_origin", json!("implicit.v1")),
        ("purpose", json!("setup")),
    ] {
        let mut bad = f.samples(2);
        bad["samples"][0][key] = value;
        assert_eq!(
            f.call("POST", "/training-exports", 0, bad).await.status,
            400
        );
    }
    let other = Fixture::new().await;
    let mut bad = f.samples(2);
    bad["samples"][0]["candidate_id"] = json!(other.records[0].id);
    assert!(f.call("POST", "/training-exports", 0, bad).await.status >= 400);
    let mut no_export = f.request(
        "GET",
        &format!("/training-exports/{export_id}"),
        0,
        Value::Null,
    );
    no_export
        .scope
        .capabilities
        .retain(|c| c != "memory.export");
    assert!(f.service.dispatch(no_export).await.status >= 400);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 0);
}
#[tokio::test]
async fn ab_promote_rollback_rate_limit_timeout_and_retirement_use_safe_incumbent() {
    let f = Fixture::new().await;
    let (_, artifact) = f.promoted().await;
    let ranked = f.rank(Purpose::Recall).await.unwrap();
    assert_eq!(
        ranked.report["active"], "memory.learned_rerank",
        "{}",
        ranked.report
    );
    assert_eq!(ranked.threshold, Some(0.85));
    f.fake.behavior.store(1, Ordering::SeqCst);
    let ranked = f.rank(Purpose::Recall).await.unwrap();
    assert_eq!(ranked.report["active"], "memory.rerank");
    assert_eq!(ranked.report["attempts"][0]["state"], "fallback");
    f.fake.behavior.store(3, Ordering::SeqCst);
    let learned = f.fake.learned.load(Ordering::SeqCst);
    let completed = f.fake.completed.load(Ordering::SeqCst);
    let cancelled = f.fake.cancelled.load(Ordering::SeqCst);
    // This scenario deliberately exercises the public 350/1500 ms budgets;
    // other assertions test model/policy behavior with bounded DB-test windows.
    let ranked = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        f.rank_production_budget(Purpose::Replay),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(ranked.report["active"], "memory.rerank");
    assert_eq!(f.fake.learned.load(Ordering::SeqCst), learned + 1);
    assert_eq!(f.fake.completed.load(Ordering::SeqCst), completed);
    assert_eq!(f.fake.cancelled.load(Ordering::SeqCst), cancelled + 1);
    assert_eq!(ranked.report["attempts"][0]["state"], "fallback");
    assert_eq!(
        ranked.report["attempts"][0]["message"],
        Error::Timeout.to_string()
    );
    let timeout_receipt: Uuid =
        serde_json::from_value(ranked.report["attempts"][0]["usage_receipt"].clone()).unwrap();
    let timeout_state: String =
        sqlx::query_scalar("SELECT state FROM memory_provider_usage WHERE id=$1")
            .bind(timeout_receipt)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(timeout_state, "failed");
    let (class, limit, finished): (Option<String>, Option<i64>, bool) = sqlx::query_as(
        "SELECT failure->>'class',(failure->>'limit_ms')::bigint,finished_at IS NOT NULL FROM memory_provider_usage WHERE id=$1",
    )
    .bind(timeout_receipt)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(
        (class.as_deref(), limit, finished),
        (Some("timeout"), Some(350), true)
    );
    let failed:i64=sqlx::query_scalar("SELECT count(*) FROM memory_provider_usage WHERE binding_id=$1 AND surface='memory.learned_rerank' AND state='failed'")
        .bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
    assert!(failed >= 2);
    f.ok("POST", "/incumbent", 1, json!({})).await;
    assert_eq!(
        f.rank(Purpose::Recall).await.unwrap().report["active"],
        "memory.rerank"
    );
    let evidence: Uuid =
        sqlx::query_scalar("SELECT id FROM memory_rerank_evaluations WHERE artifact_id=$1")
            .bind(artifact)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    f.ok(
        "POST",
        "/rollback",
        2,
        json!({"artifact_id":artifact,"evaluation_id":evidence}),
    )
    .await;
    f.fake.behavior.store(0, Ordering::SeqCst);
    assert_eq!(
        f.rank(Purpose::Recall).await.unwrap().report["active"],
        "memory.learned_rerank"
    );
    f.ok(
        "POST",
        &format!("/artifacts/{artifact}/retire"),
        1,
        json!({}),
    )
    .await;
    assert_eq!(
        f.rank(Purpose::Recall).await.unwrap().report["active"],
        "memory.rerank"
    );
    let ready:i64=sqlx::query_scalar("SELECT count(*) FROM memory_provider_usage WHERE binding_id=$1 AND surface='memory.learned_rerank' AND response IS NOT NULL")
        .bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
    assert_eq!(ready, 0);
    assert_eq!(
        f.call(
            "POST",
            "/promote",
            4,
            json!({"artifact_id":artifact,"evaluation_id":evidence})
        )
        .await
        .status,
        404
    );
}
#[tokio::test]
async fn erasure_quarantines_weights_cleans_exports_evidence_cache_and_denies_late_scores() {
    use crate::memory::store::items::{family::Selector, Confirmation};
    let mut f = Fixture::new().await;
    let (export, artifact) = f.promoted().await;
    let q = memory_protocol::memory::retrieval::Recall {
        query: "Synthetic deploy".into(),
        ..Default::default()
    };
    let retrieval = f.retrieval();
    // This setup tests learned selection and cache reuse, not provider latency.
    // Freeze deadlines across DB I/O so host load cannot select the incumbent.
    let clock = crate::memory::retrieval::timing::test_clock::pause().await;
    let recalled = retrieval
        .recall(&f.scope, &f.fence, q.clone(), false)
        .await
        .unwrap();
    assert_eq!(recalled["reranking"]["active"], "memory.learned_rerank");
    assert_eq!(
        retrieval
            .recall(&f.scope, &f.fence, q, false)
            .await
            .unwrap()["cache_hit"],
        true
    );
    assert!(!f.rank(Purpose::Recall).await.unwrap().scores.is_empty());
    tokio::time::resume();
    drop(clock);
    let selector = Selector::Item {
        id: f.records[0].id.clone(),
    };
    let preview = f
        .service
        .store
        .preview_erasure(&f.scope, &f.fence, selector.clone())
        .await
        .unwrap();
    let ledger = Uuid::new_v4();
    f.fake.behavior.store(3, Ordering::SeqCst);
    let call = f.rank(Purpose::Recall);
    let erase = async {
        f.fake.started.notified().await;
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            f.service.store.fence(
                &f.scope,
                &f.fence,
                selector,
                Confirmation {
                    preview_id: preview.id,
                    digest: preview.digest,
                },
                ledger,
                1,
            ),
        )
        .await
        .unwrap()
        .unwrap();
    };
    let (result, _) = tokio::join!(call, erase);
    assert!(result.is_err());
    f.fence.deletion_watermark = 1;
    assert!(f
        .service
        .verify_absent(&f.scope, &f.fence, ledger)
        .await
        .unwrap());
    assert!(f
        .service
        .erase_batch(&f.scope, &f.fence, ledger)
        .await
        .unwrap());
    let (state, files): (String, Option<Value>) =
        sqlx::query_as("SELECT state,files FROM memory_rerank_artifacts WHERE id=$1")
            .bind(artifact)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(state, "quarantined");
    assert!(files.is_none());
    assert_eq!(
        f.call(
            "GET",
            &format!("/training-exports/{export}"),
            0,
            Value::Null
        )
        .await
        .status,
        404
    );
    let evals:i64=sqlx::query_scalar("SELECT count(*) FROM memory_rerank_evaluations WHERE artifact_id=$1 AND evidence IS NOT NULL").bind(artifact).fetch_one(&f.pool).await.unwrap();
    assert_eq!(evals, 0);
    let caches: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_cache WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(caches, 0);
    assert!(
        sqlx::query("UPDATE memory_rerank_artifacts SET state='ready' WHERE id=$1")
            .bind(artifact)
            .execute(&f.pool)
            .await
            .is_err()
    );
    f.records.remove(0);
    f.fake.behavior.store(0, Ordering::SeqCst);
    assert_eq!(
        f.rank(Purpose::Recall).await.unwrap().report["active"],
        "memory.rerank"
    );
}
#[tokio::test]
async fn failed_quality_or_expired_connection_cannot_promote_and_replay_is_bounded() {
    let f = Fixture::new().await;
    f.configure().await;
    let (_, artifact) = f.artifact().await;
    let mut weak = f.evaluation(artifact);
    for o in &mut weak.observations {
        o.challenger = o.incumbent;
    }
    let evidence = f.ok("POST", "/evaluations", 0, json!(weak)).await;
    assert_eq!(evidence["evidence"]["promotable"], false);
    assert_eq!(
        f.call(
            "POST",
            "/promote",
            0,
            json!({"artifact_id":artifact,"evaluation_id":evidence["id"]})
        )
        .await
        .status,
        403
    );
    let mut oversized = f.evaluation(artifact);
    let original = oversized.observations[0].clone();
    oversized.observations = (0..51)
        .map(|i| {
            let mut o = original.clone();
            o.case_id = i.to_string();
            o
        })
        .collect();
    assert_eq!(
        f.call("POST", "/evaluations", 0, json!(oversized))
            .await
            .status,
        400
    );
    let evidence = f
        .ok("POST", "/evaluations", 0, json!(f.evaluation(artifact)))
        .await;
    sqlx::query("UPDATE memory_provider_assignments SET active_checked_at=now()-interval '16 minutes' WHERE binding_id=$1 AND surface='memory.learned_rerank'").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    assert_eq!(
        f.call(
            "POST",
            "/promote",
            0,
            json!({"artifact_id":artifact,"evaluation_id":evidence["id"]})
        )
        .await
        .status,
        409
    );
}

#[tokio::test]
async fn query_privacy_is_not_inferred_from_normal_candidate_documents() {
    let f = Fixture::new().await;
    f.configure().await;
    let ranked = f.rank(Purpose::Recall).await.unwrap();
    assert!(!ranked.scores.is_empty());
    let before = f.fake.calls.load(Ordering::SeqCst);
    let q = memory_protocol::memory::retrieval::Recall {
        query: "password=synthetic-secret".into(),
        ..Default::default()
    };
    let reply = f
        .service
        .rank(
            &f.scope,
            &f.fence,
            &q,
            &[(f.records[0].id.clone(), 1)],
            Purpose::Recall,
        )
        .await
        .unwrap();
    assert!(reply.scores.is_empty());
    sqlx::query("UPDATE memory_provider_policies SET policy=jsonb_set(policy,'{sensitivities}','[\"normal\"]'::jsonb) WHERE scope_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    assert!(f.rank(Purpose::Recall).await.unwrap().scores.is_empty());
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), before);
}

#[tokio::test]
async fn second_corpus_change_reuses_scoped_scores_after_fresh_authorization() {
    use crate::memory::retrieval::timing::{self, Stage};
    use std::sync::{atomic::AtomicUsize, Arc};
    let f = Fixture::new().await;
    f.configure().await;
    let pool = f.pool.clone();
    let binding = f.scope.binding_id;
    let ids: Vec<String> = f.records.iter().map(|r| r.id.clone()).collect();
    let changes = Arc::new(AtomicUsize::new(0));
    let hook = Arc::new(move |stage| {
        let pool = pool.clone();
        let changes = changes.clone();
        let ids = ids.clone();
        Box::pin(async move {
            let expected = match stage {
                Stage::CandidateReadmission => 0,
                Stage::PostRerankAuthorization => 1,
                _ => return,
            };
            if changes
                .compare_exchange(expected, expected + 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                // EX-295: a moved number alone repeats nothing, so each write changes
                // a candidate: it is marked stale. Its revision stays, and with it
                // the score that is paid for.
                sqlx::query("WITH mark AS (INSERT INTO memory_maintenance_evidence(id,binding_id,item_id,item_revision,action,evidence) VALUES(gen_random_uuid(),$1,$2,1,'stale','{}')) UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1")
                    .bind(binding).bind(&ids[expected]).execute(&pool).await.unwrap();
            }
        }) as std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
    });
    let retrieval = f.retrieval();
    let q = memory_protocol::memory::retrieval::Recall {
        query: "Synthetic deploy".into(),
        ..Default::default()
    };
    let before = f.fake.calls.load(Ordering::SeqCst);
    let _clock = timing::test_clock::pause().await;
    let reply = timing::TEST_STAGE
        .scope(hook, retrieval.recall(&f.scope, &f.fence, q, false))
        .await
        .unwrap();
    tokio::time::resume();
    assert_eq!(reply["reranking"]["applied"], true);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 1);
    let attempts: Vec<i32> = sqlx::query_scalar(
        "SELECT (timing->>'attempts')::int FROM memory_recall_observations WHERE binding_id=$1",
    )
    .bind(binding)
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(attempts, vec![3]);
}

/// EX-295: a moved number alone repeats nothing, another reranker or another limit
/// does. Each comes after the scores are in.
#[tokio::test]
async fn a_changed_reranker_or_limit_in_the_middle_ranks_again() {
    use crate::memory::retrieval::timing::{self, Stage};
    use std::sync::{atomic::AtomicBool, Arc};
    for (change, repeated) in [("health", 0), ("assignment", 1), ("limit", 1)] {
        let f = Arc::new(Fixture::new().await);
        f.configure().await;
        let (writer, done) = (f.clone(), Arc::new(AtomicBool::new(false)));
        let hook = Arc::new(move |stage| {
            let (f, done) = (writer.clone(), done.clone());
            Box::pin(async move {
                if stage != Stage::PostRerankAuthorization || done.swap(true, Ordering::SeqCst) {
                    return;
                }
                let set = match change {
                    "health" => "active_checked_at=clock_timestamp()",
                    "assignment" => "revision=revision+1,active_revision=active_revision+1",
                    _ => {
                        let observations = [(true, 0.8), (true, 0.9), (false, 0.1), (false, 0.2)]
                            .into_iter()
                            .enumerate()
                            .map(|(i, (expected, score))| CalibrationObservation {
                                case_id: format!("changed-{i}"),
                                expected,
                                score,
                                latency_ms: 1,
                            })
                            .collect();
                        let calibration = CalibrationRequest {
                            model: local_model(false),
                            fixture_sha256: "d".repeat(64),
                            fixture_revision: "changed-in-the-middle".into(),
                            observations,
                        };
                        f.ok("POST", "/calibrations", 0, json!(calibration)).await;
                        return;
                    }
                };
                sqlx::query(&format!("UPDATE memory_provider_assignments SET {set} WHERE binding_id=$1 AND surface='memory.rerank'"))
                    .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
            }) as std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
        });
        let q = memory_protocol::memory::retrieval::Recall {
            query: "Synthetic deploy".into(),
            ..Default::default()
        };
        let before = f.fake.calls.load(Ordering::SeqCst);
        let number = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT snapshot_revision FROM memory_item_store_state WHERE binding_id=$1",
            )
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap()
        };
        let searched = number().await;
        let _clock = timing::test_clock::pause().await;
        let reply = timing::TEST_STAGE
            .scope(hook, f.retrieval().recall(&f.scope, &f.fence, q, false))
            .await
            .unwrap();
        tokio::time::resume();
        assert!(number().await > searched, "{change} moves the number");
        assert_eq!(reply["reranking"]["applied"], true, "{change}");
        assert_eq!(
            f.fake.calls.load(Ordering::SeqCst),
            before + 1 + repeated,
            "{change}"
        );
        let attempts: i32 = sqlx::query_scalar(
            "SELECT (timing->>'attempts')::int FROM memory_recall_observations WHERE binding_id=$1",
        )
        .bind(f.scope.binding_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        assert_eq!(attempts as usize, 1 + repeated, "{change}");
    }
}

#[tokio::test]
async fn scoped_incumbent_timeout_keeps_lexical_results_and_marks_receipt() {
    let f = Fixture::new().await;
    f.configure().await;
    f.fake.behavior.store(6, Ordering::SeqCst);
    let retrieval = f.retrieval();
    for automatic in [false, true] {
        let q = memory_protocol::memory::retrieval::Recall {
            query: "Synthetic deploy".into(),
            automatic,
            query_source: Some("task_start".into()),
            ..Default::default()
        };
        let reply = retrieval
            .recall(&f.scope, &f.fence, q, automatic)
            .await
            .unwrap();
        assert_eq!(reply["degraded"], true);
        assert_eq!(reply["reranking"]["applied"], false);
        assert!(reply["reranking"]["attempts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["failure"]["class"] == "timeout"));
        if automatic {
            // EX-170: a task start delivers nothing the reranker did not score.
            assert_eq!(reply["memory_item_ids"], json!([]));
        } else {
            assert!(!reply["items"].as_array().unwrap().is_empty());
        }
        let id: Uuid = serde_json::from_value(reply["recall_id"].clone()).unwrap();
        let timed_out: bool =
            sqlx::query_scalar("SELECT rerank_timeout FROM memory_retrieval_receipts WHERE id=$1")
                .bind(id)
                .fetch_one(&f.pool)
                .await
                .unwrap();
        assert!(timed_out);
    }
}

#[tokio::test]
async fn mem282_dispatched_quota_is_final_even_if_a_second_call_would_score() {
    let f = Fixture::new().await;
    f.configure().await;
    f.fake.quota.store(1, Ordering::SeqCst);
    let q = memory_protocol::memory::retrieval::Recall {
        query: "Synthetic deploy".into(),
        ..Default::default()
    };
    let reply = f
        .retrieval()
        .recall(&f.scope, &f.fence, q, false)
        .await
        .unwrap();
    assert_eq!(reply["reranking"]["applied"], false);
    assert_eq!(reply["reranker_unavailable"]["class"], "quota");
    let attempts = reply["reranking"]["attempts"].as_array().unwrap();
    assert_eq!(
        attempts
            .iter()
            .filter(|a| a["surface"] == "memory.rerank")
            .count(),
        1,
        "no second effect after a dispatched refusal"
    );
    let dispatched: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_provider_usage WHERE binding_id=$1 AND surface='memory.rerank' AND purpose='recall' AND dispatched_at IS NOT NULL",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(dispatched, 1);
    let reliability: Value = sqlx::query_scalar(
        "SELECT timing->'reliability' FROM memory_recall_observations WHERE binding_id=$1",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(reliability["reranker"], "failed");
    assert_eq!(reliability["retried"], 0);
}

#[tokio::test]
async fn mem187_reranker_out_of_quota_is_one_stated_and_counted_outcome_for_both_lookups() {
    let f = Fixture::new().await;
    f.configure().await;
    f.fake.quota.store(100, Ordering::SeqCst);
    let retrieval = f.retrieval();
    for automatic in [false, true] {
        let q = memory_protocol::memory::retrieval::Recall {
            query: format!("Synthetic deploy {automatic}"),
            automatic,
            query_source: Some("task_start".into()),
            ..Default::default()
        };
        let reply = retrieval
            .recall(&f.scope, &f.fence, q, automatic)
            .await
            .unwrap();
        assert_eq!(reply["degraded"], true);
        assert_eq!(reply["reranker_unavailable"]["class"], "quota");
        if automatic {
            assert_eq!(
                reply["reranker_unavailable"]["behaviour"],
                "no_ranked_memory"
            );
            assert_eq!(reply["memory_item_ids"], json!([]));
        } else {
            assert_eq!(
                reply["reranker_unavailable"]["behaviour"],
                "similarity_order"
            );
            assert!(!reply["items"].as_array().unwrap().is_empty());
        }
    }
    let rows: Vec<(bool, Option<String>, Value)> = sqlx::query_as(
        "SELECT automatic,outcome,timing->'reliability' FROM memory_recall_observations WHERE binding_id=$1 ORDER BY created_at",
    )
    .bind(f.scope.binding_id)
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    for (_, outcome, reliability) in rows {
        assert_eq!(outcome.as_deref(), Some("degraded"));
        assert_eq!(reliability["cause"], "provider_quota");
        assert_eq!(reliability["class"], "quota");
        assert_eq!(reliability["retried"], 0);
    }
}

#[tokio::test]
async fn mem187_recorded_provider_answers_give_the_same_lookup_without_the_provider() {
    use crate::memory::providers::registry::tape::{Mode, Tape};
    use std::sync::Arc;
    let f = Fixture::new().await;
    f.configure().await;
    let dir = std::env::temp_dir().join(format!("mem187-tape-{}", Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let file = dir.join("tape.json");
    let ask = |query: &str| memory_protocol::memory::retrieval::Recall {
        query: query.into(),
        ..Default::default()
    };
    let shown = |reply: &Value| {
        reply["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| (i["id"].clone(), i["rank"].clone()))
            .collect::<Vec<_>>()
    };
    let recorder = Arc::new(Tape::new(Mode::Record, file.clone()).unwrap());
    let first = f
        .retrieval_with_tape(recorder.clone())
        .recall(&f.scope, &f.fence, ask("Synthetic deploy"), false)
        .await
        .unwrap();
    let ranking = &first["reranking"];
    assert_eq!(ranking["applied"], true, "{ranking}");
    let asked = f.fake.calls.load(Ordering::SeqCst);
    assert!(asked >= 1);
    // A refused call is not kept: replaying it fails as not recorded.
    f.fake.quota.store(100, Ordering::SeqCst);
    let refused = f
        .retrieval_with_tape(recorder)
        .recall(&f.scope, &f.fence, ask("Synthetic release"), false)
        .await
        .unwrap();
    assert_eq!(refused["reranker_unavailable"]["class"], "quota");
    f.fake.quota.store(0, Ordering::SeqCst);
    let calls = f.fake.calls.load(Ordering::SeqCst);

    sqlx::query("DELETE FROM memory_retrieval_cache WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    let replay = f.retrieval_with_tape(Arc::new(Tape::new(Mode::Replay, file.clone()).unwrap()));
    let second = replay
        .recall(&f.scope, &f.fence, ask("Synthetic deploy"), false)
        .await
        .unwrap();
    assert_eq!(
        f.fake.calls.load(Ordering::SeqCst),
        calls,
        "a replay asks no provider"
    );
    assert_eq!(second["reranking"]["applied"], true);
    assert_eq!(shown(&first), shown(&second));
    let missing = replay
        .recall(&f.scope, &f.fence, ask("Synthetic release"), false)
        .await
        .unwrap();
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls);
    assert_eq!(missing["reranker_unavailable"]["class"], "failed");
    let not_recorded: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_provider_usage WHERE binding_id=$1 AND failure->>'subtype'='not_recorded'")
        .bind(f.scope.binding_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert!(not_recorded >= 1);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn unrelated_corpus_revision_during_scoped_rerank_keeps_verified_scores() {
    let f = Fixture::new().await;
    f.configure().await;
    let before = f.fake.calls.load(Ordering::SeqCst);
    f.fake.behavior.store(7, Ordering::SeqCst);
    let call = f.rank(Purpose::Recall);
    let change = async {
        f.fake.started.notified().await;
        sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1")
            .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
        f.fake.resumed.notify_one();
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(call, change)
    })
    .await
    .unwrap();
    let result = result.unwrap();
    assert_eq!(result.report["applied"], true);
    assert!(!result.scores.is_empty());
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 1);
}

#[tokio::test]
async fn cached_rerank_response_rechecks_assignment_and_source_authority() {
    use crate::memory::store::items::{family::Selector, Confirmation};
    let mut f = Fixture::new().await;
    f.configure().await;
    let outcome = f.rank(Purpose::Recall).await.unwrap();
    let q = memory_protocol::memory::retrieval::Recall {
        query: "Synthetic deploy".into(),
        ..Default::default()
    };
    let mut a = f
        .service
        .store
        .access(&f.scope, &f.fence, "recall", false)
        .await
        .unwrap();
    assert!(f.service.reusable(&mut a, &q, &outcome).await.unwrap());
    a.commit().await.unwrap();
    sqlx::query("UPDATE memory_provider_assignments SET revision=revision+1,active_revision=active_revision+1 WHERE binding_id=$1 AND surface='memory.rerank'")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    let mut a = f
        .service
        .store
        .access(&f.scope, &f.fence, "recall", false)
        .await
        .unwrap();
    assert!(!f.service.reusable(&mut a, &q, &outcome).await.unwrap());
    a.commit().await.unwrap();
    let selector = Selector::Item {
        id: f.records[0].id.clone(),
    };
    let preview = f
        .service
        .store
        .preview_erasure(&f.scope, &f.fence, selector.clone())
        .await
        .unwrap();
    f.service
        .store
        .fence(
            &f.scope,
            &f.fence,
            selector,
            Confirmation {
                preview_id: preview.id,
                digest: preview.digest,
            },
            Uuid::new_v4(),
            1,
        )
        .await
        .unwrap();
    f.fence.deletion_watermark = 1;
    let mut a = f
        .service
        .store
        .access(&f.scope, &f.fence, "recall", false)
        .await
        .unwrap();
    assert!(f.service.reusable(&mut a, &q, &outcome).await.is_err());
    a.commit().await.unwrap();
}

#[tokio::test]
async fn batched_source_liveness_checks_every_identity_and_revocation() {
    let f = Fixture::new().await;
    let selection = Selection {
        workspace_id: None,
        observation_id: None,
    };
    let mut a = f
        .service
        .store
        .access(&f.scope, &f.fence, "recall", false)
        .await
        .unwrap();
    let mut sources = Vec::new();
    for record in &f.records {
        sources.extend(
            source::hydrate(&mut a, &record.id, &selection)
                .await
                .unwrap()
                .1,
        );
    }
    let records = source::verified_records(&mut a, &sources, &selection)
        .await
        .unwrap();
    assert_eq!(records.len(), f.records.len());
    for record in &records {
        assert_eq!(
            record.content,
            f.records
                .iter()
                .find(|r| r.id == record.id)
                .unwrap()
                .content
        );
    }
    a.commit().await.unwrap();
    let reference = memory_protocol::memory::jobs::Reference {
        scope: f.scope.clone(),
        fence: f.fence.clone(),
        purpose: Purpose::Recall,
        workspace_id: None,
        observation_id: None,
        egress_revision: 0,
        sources,
    };
    f.service
        .providers
        .rerank_current(&reference)
        .await
        .unwrap();
    let mut foreign = reference.clone();
    foreign.sources.clear();
    foreign.scope.tenant_id = Uuid::new_v4();
    assert!(matches!(
        f.service.providers.rerank_current(&foreign).await,
        Err(Error::Cancelled)
    ));
    // Verified records still cannot authorize caller-supplied replacement text.
    let input = json!({"query":"Synthetic deploy", "documents":records.iter().map(|record|
        json!({"id":record.id,"text":"forged preview"})).collect::<Vec<_>>()});
    let calls = f.fake.calls.load(Ordering::SeqCst);
    assert!(matches!(
        f.service
            .providers
            .rerank_call(&reference, Uuid::new_v4(), Surface::Rerank, 1, &input)
            .await,
        Err(Error::Denied)
    ));
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls);
    // An invalid member anywhere in a multi-source set must reject the whole call.
    for index in 0..reference.sources.len() {
        for field in 0..4 {
            let mut stale = reference.clone();
            let source = &mut stale.sources[index];
            match field {
                0 => source.id = "missing-synthetic-source".into(),
                1 => source.revision += 1,
                2 => source.lineage = Uuid::new_v4(),
                _ => source.incarnation = Uuid::new_v4(),
            }
            assert!(matches!(
                f.service.providers.rerank_current(&stale).await,
                Err(Error::Cancelled)
            ));
        }
    }
    // Sources are immutable: seed separate synthetic incarnations in each
    // rejected state instead of trying to mutate or restore an existing row.
    for payload in [
        Some(json!({"revoked": true})),
        Some(json!({"metadata": {"revoked": true}})),
        Some(json!({"deleted_at": "2026-01-01T00:00:00Z"})),
        None,
    ] {
        let mut revoked = reference.clone();
        let source = revoked.sources.last_mut().unwrap();
        source.incarnation = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_item_sources(tenant_id,item_id,id,incarnation_id,payload) VALUES($1,$2,$3,$4,$5)")
            .bind(f.scope.tenant_id).bind(&source.id).bind(Uuid::new_v4().to_string())
            .bind(source.incarnation).bind(payload).execute(&f.pool).await.unwrap();
        let mut a = f
            .service
            .store
            .access(&f.scope, &f.fence, "recall", false)
            .await
            .unwrap();
        assert!(matches!(
            source::verified_records(&mut a, &revoked.sources, &selection).await,
            Err(Error::Denied)
        ));
        a.commit().await.unwrap();
        assert!(matches!(
            f.service.providers.rerank_current(&revoked).await,
            Err(Error::Cancelled)
        ));
    }
    f.service
        .providers
        .rerank_current(&reference)
        .await
        .unwrap();
    let erased = reference.sources.last().unwrap();
    sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id,source_incarnation) VALUES($1,$2,$3,1,$4,$5)")
        .bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(Uuid::new_v4())
        .bind(erased.lineage).bind(erased.incarnation).execute(&f.pool).await.unwrap();
    assert!(matches!(
        f.service.providers.rerank_current(&reference).await,
        Err(Error::Cancelled)
    ));
}

#[tokio::test]
async fn calibrated_threshold_only_orders_deliberate_recall() {
    use crate::memory::retrieval::{provider, Retrieval};
    use memory_protocol::memory::retrieval::{ModelSpace, Recall};
    use std::sync::Arc;

    struct ControlledEmbedding(ModelSpace);
    #[async_trait::async_trait]
    impl provider::Provider for ControlledEmbedding {
        fn space(&self) -> ModelSpace {
            self.0.clone()
        }
        fn cloud(&self) -> bool {
            false
        }
        async fn embed(&self, _: &str) -> std::result::Result<provider::Embedding, ()> {
            Ok(provider::Embedding {
                space: self.0.clone(),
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

    for (exact, semantic, count) in [
        (false, true, 2),
        (true, false, 2),
        (true, true, 2),
        (false, true, 1),
        (true, false, 1),
        (true, true, 1),
    ] {
        let f = Fixture::controlled_candidates(exact, count).await;
        f.configure().await;
        let space = ModelSpace {
            // Exercise the known space's lexical-rescue policy, using only
            // a local constant vector; this is not a model-quality test.
            model: "openrouter-voyage:voyageai/voyage-4-large".into(),
            revision: "controlled-test".into(),
            dimensions: 2,
            normalization: "unit".into(),
            query_encoding: "query".into(),
            document_encoding: "document".into(),
            assignment_revision: 1,
        };
        let retrieval = if semantic {
            sqlx::query("INSERT INTO memory_retrieval_config(binding_id,model_space,provider_allowed) VALUES($1,$2,true)")
                .bind(f.scope.binding_id).bind(json!(space)).execute(&f.pool).await.unwrap();
            for r in &f.records {
                sqlx::query("INSERT INTO memory_retrieval_vectors(tenant_id,item_id,item_revision,model_space,embedding) VALUES($1,$2,1,$3,ARRAY[1.0,0.0]::double precision[])")
                    .bind(f.scope.tenant_id).bind(&r.id).bind(json!(space)).execute(&f.pool).await.unwrap();
            }
            Retrieval {
                store: f.service.store.clone(),
                provider: Some(Arc::new(super::super::retrieval::RetrievalProvider {
                    rerank: f.service.clone(),
                    embedding: Some(Arc::new(ControlledEmbedding(space.clone()))),
                    space,
                })),
            }
        } else {
            f.retrieval()
        };
        let query = |phase: &str| Recall {
            query: format!(
                "{} Synthetic deploy {phase}",
                if exact { "RS-CUTOFF-47" } else { "" }
            ),
            ..Default::default()
        };
        f.fake.behavior.store(8, Ordering::SeqCst);
        let uncalibrated = retrieval
            .recall(&f.scope, &f.fence, query("uncalibrated"), false)
            .await
            .unwrap();
        assert_eq!(
            uncalibrated["reranking"]["score_policy"],
            "order_only_uncalibrated"
        );
        assert!(!uncalibrated["items"].as_array().unwrap().is_empty());
        let observations = [(true, 0.8), (true, 0.9), (false, 0.1), (false, 0.2)]
            .into_iter()
            .enumerate()
            .map(|(i, (expected, score))| CalibrationObservation {
                case_id: format!("controlled-{i}"),
                expected,
                score,
                latency_ms: 1,
            })
            .collect();
        f.ok(
            "POST",
            "/calibrations",
            0,
            json!(CalibrationRequest {
                model: local_model(false),
                fixture_sha256: "d".repeat(64),
                fixture_revision: "controlled-score-regression".into(),
                observations,
            }),
        )
        .await;
        let rejected = retrieval
            .recall(&f.scope, &f.fence, query("rejected"), false)
            .await
            .unwrap();
        assert_eq!(rejected["cache_hit"], false);
        assert_eq!(rejected["semantic_available"], semantic);
        assert_eq!(rejected["reranking"]["score_policy"], "model_calibrated");
        assert_eq!(
            rejected["items"].as_array().unwrap().len(),
            count,
            "exact={exact} semantic={semantic} count={count}"
        );

        f.fake.behavior.store(0, Ordering::SeqCst);
        let accepted = retrieval
            .recall(&f.scope, &f.fence, query("accepted"), false)
            .await
            .unwrap();
        assert_eq!(accepted["items"].as_array().unwrap().len(), count);
        let score = accepted["items"][0]["rerank_score"].as_f64().unwrap();
        assert!((score - 0.9).abs() < 0.001);
        assert_eq!(
            accepted["reranking"]["recall_policy"],
            "reranked_half_budget_deliberate/v2"
        );

        f.fake.behavior.store(2, Ordering::SeqCst);
        let outage = retrieval
            .recall(&f.scope, &f.fence, query("outage"), false)
            .await
            .unwrap();
        assert!(
            !outage["items"].as_array().unwrap().is_empty(),
            "unavailable reranking retains fallback"
        );
    }
}

/// EX-298: a refused ranking frees no slot, so it wakes no waiting lookup.
#[tokio::test]
async fn a_ranking_refused_for_a_full_limit_wakes_no_other_lookup() {
    let f = Fixture::new().await;
    f.configure().await;
    // The account's only slot is taken by a call of another lookup.
    sqlx::query("UPDATE memory_provider_policies SET policy=jsonb_set(policy,'{limits,concurrency}','1') WHERE tenant_id=$1")
        .bind(f.scope.tenant_id).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_provider_usage(id,tenant_id,binding_id,actor_id,surface,assignment_revision,assignment,state,purpose,requests_reserved,reserved_microusd,lineages,incarnations,expires_at) VALUES($1,$2,$3,$4,'memory.rerank',1,'{}','dispatched','recall',1,0,'{}','{}',clock_timestamp()+interval '10 minutes')")
        .bind(Uuid::new_v4()).bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(f.scope.actor_id)
        .execute(&f.pool).await.unwrap();
    let until = tokio::time::Instant::now() + std::time::Duration::from_secs(600);
    let mut waits = std::pin::pin!(f.service.providers.slot_freed(f.scope.tenant_id, until));
    let result = tokio::select! {
        biased;
        () = &mut waits => panic!("woken without a freed slot"),
        result = f.rank(Purpose::Replay) => result,
    };
    // The last step of the refused call may have woken it as well.
    tokio::select! {
        biased;
        () = &mut waits => panic!("woken without a freed slot"),
        () = std::future::ready(()) => {}
    }
    let attempts = json!(result.unwrap().report);
    assert!(attempts.to_string().contains("busy"), "{attempts}");
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 0);
}
