use super::*;
use crate::memory::store::items::Edit;

async fn edit(f: &Fixture, content: &str) -> String {
    let mut replacement = f.records[0].clone();
    replacement.content = content.into();
    f.store
        .edit(
            &f.scope,
            &f.fence,
            &f.records[0].id,
            Uuid::new_v4(),
            &Uuid::new_v4().to_string(),
            Edit {
                expected_revision: replacement.revision,
                replacement,
                applicability_confirmation: None,
            },
        )
        .await
        .unwrap()
        .item_id
}
async fn count(f: &Fixture) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_vectors")
        .fetch_one(&f.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn continuous_revision_is_durable_and_uses_current_read_space() {
    let f = Fixture::new(1).await;
    let (_, space) = query::serving(&f).await;
    let old = f
        .store
        .detail(&f.scope, &f.fence, &f.records[0].id)
        .await
        .unwrap();
    let successor = edit(
        &f,
        "Durable revised procedure: use the isolated fixture database.",
    )
    .await;
    assert_eq!(count(&f).await, 0);
    assert_eq!(f.service.advance_continuous().await.unwrap(), 1);
    // A different worker instance recovers the durable handoff after restart.
    let mut registry = crate::memory::jobs::registry::Registry::default();
    register_with(&mut registry, f.service.clone()).unwrap();
    let restarted = Worker::new(f.pool.clone(), AuthoritySelection::OwnedFixture, registry);
    assert!(restarted.run_one().await.unwrap());
    assert_eq!(count(&f).await, 1);
    let current: (String, i64, Value) =
        sqlx::query_as("SELECT item_id,item_revision,model_space FROM memory_retrieval_vectors")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(current, (successor, old.record.revision + 1, json!(space)));
    let preserved = f
        .store
        .detail(&f.scope, &f.fence, &f.records[0].id)
        .await
        .unwrap();
    assert_eq!(preserved.record, old.record);
    assert_eq!(preserved.sources, old.sources);
    let calls = f.fake.calls.load(Ordering::SeqCst);
    f.service.advance_continuous().await.unwrap();
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls);
    let status = f.ok("GET", "/status", 0, Value::Null).await;
    assert_eq!(
        status["continuous_indexing"]["states"][0]["state"],
        "indexed"
    );
}

#[tokio::test]
async fn continuous_does_not_switch_models_or_retry_uncertain_calls() {
    let f = Fixture::new(1).await;
    let (_, old_space) = query::serving(&f).await;
    f.ready(512).await;
    edit(
        &f,
        "The durable current read model remains available during a model change.",
    )
    .await;
    f.service.advance_continuous().await.unwrap();
    f.fake.behavior.store(2, Ordering::SeqCst);
    f.drain().await;
    let calls = f.fake.calls.load(Ordering::SeqCst);
    // A lost worker lease can mask the underlying uncertain receipt.
    sqlx::query("UPDATE memory_jobs SET reason='retry_exhausted' WHERE reason='outcome_unknown'")
        .execute(&f.pool)
        .await
        .unwrap();
    // Rebuilding the derived scheduler cache must retain unknown effect holds.
    sqlx::query("DELETE FROM memory_embedding_pending")
        .execute(&f.pool)
        .await
        .unwrap();
    for _ in 0..3 {
        sqlx::query("UPDATE memory_embedding_pending SET available_at=now(),last_failure_at=now()-interval '1 hour'")
            .execute(&f.pool)
            .await
            .unwrap();
        f.service.advance_continuous().await.unwrap();
        f.drain().await;
    }
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls);
    assert_eq!(count(&f).await, 0);
    let state: String = sqlx::query_scalar("SELECT state FROM memory_embedding_pending")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(state, "failed");
    let read: Value = sqlx::query_scalar("SELECT model_space FROM memory_retrieval_config")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(read, json!(old_space));
}

#[tokio::test]
async fn continuous_rechecks_sources_and_fences_before_publication() {
    for change in ["revision", "erase", "read_space", "restore"] {
        let f = Fixture::new(1).await;
        query::serving(&f).await;
        let successor = edit(&f, "A supported revised fact with an exact source.").await;
        f.service.advance_continuous().await.unwrap();
        let claim = f.worker.claim().await.unwrap().unwrap();
        f.fake.behavior.store(3, Ordering::SeqCst);
        let worker = f.worker.clone();
        let task = tokio::spawn(async move { worker.execute(claim).await });
        tokio::time::timeout(std::time::Duration::from_secs(5), f.fake.started.notified())
            .await
            .expect("provider did not reach the race barrier");
        match change {
            "revision" => {
                let mut replacement = f
                    .store
                    .detail(&f.scope, &f.fence, &successor)
                    .await
                    .unwrap()
                    .record;
                replacement.content =
                    "A newer durable correction wins the publication race.".into();
                f.store
                    .edit(
                        &f.scope,
                        &f.fence,
                        &successor,
                        Uuid::new_v4(),
                        &Uuid::new_v4().to_string(),
                        Edit {
                            expected_revision: replacement.revision,
                            replacement,
                            applicability_confirmation: None,
                        },
                    )
                    .await
                    .unwrap();
            }
            "erase" => {
                sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,lineage_id,job_id,ledger_seq) VALUES($1,$2,$3,$4,1)")
                    .bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(f.records[0].lineage_id)
                    .bind(Uuid::new_v4()).execute(&f.pool).await.unwrap();
            }
            "read_space" => {
                sqlx::query("UPDATE memory_embedding_reads SET space_id=NULL")
                    .execute(&f.pool)
                    .await
                    .unwrap();
            }
            _ => {
                sqlx::query("UPDATE memory_item_store_state SET restore_ready=false")
                    .execute(&f.pool)
                    .await
                    .unwrap();
            }
        }
        f.fake.release.notify_one();
        let _ = task.await.unwrap();
        assert_eq!(count(&f).await, 0, "{change}");
        if change == "erase" {
            let remaining: i64 =
                sqlx::query_scalar("SELECT count(*) FROM memory_embedding_pending")
                    .fetch_one(&f.pool)
                    .await
                    .unwrap();
            assert_eq!(remaining, 0);
        }
    }
}

#[tokio::test]
async fn continuous_reconciliation_repairs_missed_handoffs_and_explains_exclusions() {
    let f = Fixture::with_oversized(3, 1).await;
    query::serving(&f).await;
    sqlx::query("DELETE FROM memory_retrieval_vectors")
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM memory_embedding_pending")
        .execute(&f.pool)
        .await
        .unwrap();
    // Repeated dispatches queue each eligible memory once, within the batch
    // limit (EX-200: two at once here, not one per tick).
    f.service.advance_continuous().await.unwrap();
    f.service.advance_continuous().await.unwrap();
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_jobs WHERE state='queued'")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(queued, 2);
    assert!(queued <= crate::memory::jobs::reindex::continuous::CONTINUOUS_JOBS);
    f.drain().await;
    sqlx::query("UPDATE memory_embedding_pending SET available_at=now()")
        .execute(&f.pool)
        .await
        .unwrap();
    f.service.advance_continuous().await.unwrap();
    f.drain().await;
    assert_eq!(count(&f).await, 2);
    let reason: String =
        sqlx::query_scalar("SELECT reason FROM memory_embedding_pending WHERE state='excluded'")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(reason, "oversized");
}

#[tokio::test]
async fn continuous_queue_recovers_more_than_one_reconciliation_page() {
    let f = Fixture::new(20).await;
    // This verifies reconciliation, not worker/SQL latency on the current host.
    let _clock = crate::memory::retrieval::timing::test_clock::pause().await;
    query::serving(&f).await;
    sqlx::query("DELETE FROM memory_retrieval_vectors")
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM memory_embedding_pending")
        .execute(&f.pool)
        .await
        .unwrap();
    for round in 0..20 {
        // Advance only dispatcher due times, never job attempts/effect receipts.
        sqlx::query(
            "UPDATE memory_embedding_pending SET available_at=now() WHERE state<>'indexed'",
        )
        .execute(&f.pool)
        .await
        .unwrap();
        assert!(f.service.advance_continuous().await.unwrap() <= 32);
        let outstanding: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM memory_jobs WHERE state IN ('queued','running')",
        )
        .fetch_one(&f.pool)
        .await
        .unwrap();
        // EX-200: one tick admits a bounded batch, not one memory.
        let limit = crate::memory::jobs::reindex::continuous::CONTINUOUS_JOBS;
        assert!(outstanding <= limit);
        if round == 0 {
            assert_eq!(outstanding, limit, "a fresh backlog fills the batch");
        }
        f.drain().await;
    }
    assert_eq!(count(&f).await, 20);
    let ready: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_embedding_pending WHERE state='indexed'")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(ready, 20);
    tokio::time::resume();
}

#[tokio::test]
async fn continuous_cancel_and_safe_resume_keep_the_existing_effect() {
    let f = Fixture::new(1).await;
    query::serving(&f).await;
    edit(
        &f,
        "A durable procedure with a reviewed cancellation checkpoint.",
    )
    .await;
    f.service.advance_continuous().await.unwrap();
    let run: Uuid = sqlx::query_scalar("SELECT reindex_id FROM memory_embedding_pending")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    let status = f.status(run).await;
    let stopped = f
        .ok(
            "POST",
            &format!("/reindexes/{run}/cancel"),
            status["revision"].as_i64().unwrap(),
            Value::Null,
        )
        .await;
    assert!(f.worker.claim().await.unwrap().is_none());
    sqlx::query("UPDATE memory_embedding_pending SET available_at=now()")
        .execute(&f.pool)
        .await
        .unwrap();
    f.service.advance_continuous().await.unwrap();
    let paused: String = sqlx::query_scalar("SELECT state FROM memory_embedding_pending")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(paused, "paused");
    f.ok(
        "POST",
        &format!("/reindexes/{run}/resume"),
        stopped["revision"].as_i64().unwrap(),
        Value::Null,
    )
    .await;
    // Explicit resume must make the same continuous run publishable again.
    f.drain().await;
    assert_eq!(count(&f).await, 1);
}

#[tokio::test]
async fn archive_removes_index_handoff_without_destroying_history() {
    let f = Fixture::new(1).await;
    query::serving(&f).await;
    let mut replacement = f.records[0].clone();
    replacement.status = "archived".into();
    let receipt = f
        .store
        .edit(
            &f.scope,
            &f.fence,
            &f.records[0].id,
            Uuid::new_v4(),
            &Uuid::new_v4().to_string(),
            Edit {
                expected_revision: replacement.revision,
                replacement,
                applicability_confirmation: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(count(&f).await, 0);
    f.service.advance_continuous().await.unwrap();
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_embedding_pending")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(queued, 0);
    let old = f
        .store
        .detail(&f.scope, &f.fence, &f.records[0].id)
        .await
        .unwrap();
    assert_eq!(old.record.content, f.records[0].content);
    assert_eq!(old.successor_id, Some(receipt.item_id));
}

#[tokio::test]
async fn save_priority_deferral_recovers_promptly_and_keeps_diagnostics() {
    let f = Fixture::new(1).await;
    query::serving(&f).await;
    let item = edit(&f, "Approved procedure after save backlog drains.").await;
    let waiting = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_learning_queue(id,binding_id,kind,subject,reference,expires_at) VALUES($1,$2,'memory.agent_write_judge','capacity-fixture','{}',now()+interval '1 day')")
        .bind(waiting).bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.service.advance_continuous().await.unwrap();
    let pending: (String, bool, String, i64) = sqlx::query_as("SELECT reason,available_at<clock_timestamp()+interval '2 seconds',last_failure_reason,failure_count FROM memory_embedding_pending WHERE item_id=$1")
        .bind(&item).fetch_one(&f.pool).await.unwrap();
    assert_eq!(pending, ("capacity".into(), true, "capacity".into(), 1));
    assert_eq!(count(&f).await, 0);
    sqlx::query("UPDATE memory_learning_queue SET state='abandoned' WHERE id=$1")
        .bind(waiting)
        .execute(&f.pool)
        .await
        .unwrap();
    // Advance only scheduler time in the disposable fixture; no effect retry.
    sqlx::query("UPDATE memory_embedding_pending SET available_at=now() WHERE item_id=$1")
        .bind(&item)
        .execute(&f.pool)
        .await
        .unwrap();
    f.service.advance_continuous().await.unwrap();
    f.drain().await;
    assert_eq!(count(&f).await, 1);
    sqlx::query("UPDATE memory_embedding_pending SET available_at=now() WHERE item_id=$1")
        .bind(&item)
        .execute(&f.pool)
        .await
        .unwrap();
    f.service.advance_continuous().await.unwrap();
    let recovered: (String, Option<String>, String, bool) = sqlx::query_as("SELECT state,reason,last_failure_reason,last_failure_at IS NOT NULL FROM memory_embedding_pending WHERE item_id=$1")
        .bind(item).fetch_one(&f.pool).await.unwrap();
    assert_eq!(recovered, ("indexed".into(), None, "capacity".into(), true));
}

async fn pending_state(f: &Fixture) -> (String, i64) {
    sqlx::query_as("SELECT state,failure_count FROM memory_embedding_pending")
        .fetch_one(&f.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn continuous_retries_definite_provider_failures_after_backoff() {
    // EX-270: 154 live memories stayed `failed` for up to 50 days after a
    // provider outage because a failed run was never retried.
    let f = Fixture::new(1).await;
    query::serving(&f).await;
    edit(&f, "A memory saved while the embedding provider was down.").await;
    f.fake.behavior.store(8, Ordering::SeqCst);
    f.service.advance_continuous().await.unwrap();
    f.drain().await;
    assert_eq!(count(&f).await, 0);
    sqlx::query("UPDATE memory_embedding_pending SET available_at=now()")
        .execute(&f.pool)
        .await
        .unwrap();
    f.service.advance_continuous().await.unwrap();
    assert_eq!(pending_state(&f).await, ("failed".into(), 1));
    // The provider recovers, but the backoff has not elapsed: no new call.
    f.fake.behavior.store(0, Ordering::SeqCst);
    let calls = f.fake.calls.load(Ordering::SeqCst);
    sqlx::query("UPDATE memory_embedding_pending SET available_at=now()")
        .execute(&f.pool)
        .await
        .unwrap();
    f.service.advance_continuous().await.unwrap();
    f.drain().await;
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls);
    assert_eq!(pending_state(&f).await, ("failed".into(), 1));
    // A recheck does not restart the failure clock; the item is next due
    // when its backoff (at most 30 minutes) ends.
    let due_in: i64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM available_at-last_failure_at)::bigint FROM memory_embedding_pending",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(due_in, 60);
    // Once exactly the first minute elapses the item gets a fresh run.
    sqlx::query("UPDATE memory_embedding_pending SET available_at=now(),last_failure_at=now()-interval '1 minute'")
        .execute(&f.pool)
        .await
        .unwrap();
    f.service.advance_continuous().await.unwrap();
    f.drain().await;
    assert_eq!(count(&f).await, 1);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls + 1);
    let retired: (String, Option<String>) = sqlx::query_as(
        "SELECT state,reason FROM memory_embedding_reindexes WHERE continuous ORDER BY created_at LIMIT 1",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(retired, ("failed".into(), Some("retried".into())));
    sqlx::query("UPDATE memory_embedding_pending SET available_at=now()")
        .execute(&f.pool)
        .await
        .unwrap();
    f.service.advance_continuous().await.unwrap();
    assert_eq!(pending_state(&f).await.0, "indexed");
}

#[tokio::test]
async fn continuous_backoff_grows_and_stays_within_half_an_hour() {
    let f = Fixture::new(1).await;
    query::serving(&f).await;
    edit(&f, "A memory whose provider keeps failing.").await;
    f.fake.behavior.store(8, Ordering::SeqCst);
    let initial_calls = f.fake.calls.load(Ordering::SeqCst);
    for round in 0..7 {
        if round == 0 {
            f.service.advance_continuous().await.unwrap();
        } else {
            // Backoff elapsed: the retry admits a fresh run that fails again.
            sqlx::query("UPDATE memory_embedding_pending SET available_at=now(),last_failure_at=now()-interval '1 hour'")
                .execute(&f.pool).await.unwrap();
            f.service.advance_continuous().await.unwrap();
        }
        f.drain().await;
        sqlx::query("UPDATE memory_embedding_pending SET available_at=now()")
            .execute(&f.pool)
            .await
            .unwrap();
        f.service.advance_continuous().await.unwrap();
        let (state, failures) = pending_state(&f).await;
        assert_eq!((state.as_str(), failures), ("failed", round + 1));
        if round < 6 {
            let wait: i64 = sqlx::query_scalar(
                "SELECT extract(epoch FROM available_at-last_failure_at)::bigint FROM memory_embedding_pending",
            )
            .fetch_one(&f.pool)
            .await
            .unwrap();
            assert_eq!(wait, [60, 120, 240, 480, 960, 1800][round as usize]);
        }
    }
    // Even a rebuilt cache and a recovered provider cannot spend beyond
    // the six retries for this source. Diagnostics survive as a failed row.
    f.fake.behavior.store(0, Ordering::SeqCst);
    sqlx::query("DELETE FROM memory_embedding_pending")
        .execute(&f.pool)
        .await
        .unwrap();
    for _ in 0..2 {
        sqlx::query("UPDATE memory_embedding_pending SET available_at=now(),last_failure_at=now()-interval '1 hour'")
            .execute(&f.pool).await.unwrap();
        f.service.advance_continuous().await.unwrap();
        f.drain().await;
    }
    let reason: String = sqlx::query_scalar("SELECT reason FROM memory_embedding_pending")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(reason, "retry_limit");
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), initial_calls + 7);
    assert_eq!(count(&f).await, 0);
}

#[tokio::test]
async fn memories_without_a_vector_come_before_rechecks_of_indexed_ones() {
    let f = Fixture::new(1).await;
    query::serving(&f).await;
    // More overdue rechecks than one tick reads, all older than the new memory.
    for n in 0..40 {
        sqlx::query("INSERT INTO memory_embedding_pending(binding_id,item_id,item_revision,state,available_at) VALUES($1,$2,1,'indexed',now()-interval '3 hours')")
            .bind(f.scope.binding_id)
            .bind(format!("recheck-{n}"))
            .execute(&f.pool)
            .await
            .unwrap();
    }
    edit(&f, "A new memory that must not wait behind rechecks.").await;
    f.service.advance_continuous().await.unwrap();
    let state: String = sqlx::query_scalar(
        "SELECT state FROM memory_embedding_pending WHERE item_id NOT LIKE 'recheck-%' AND state<>'indexed'",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(state, "queued");
    f.drain().await;
    assert_eq!(count(&f).await, 1);
}

#[tokio::test]
async fn sustained_intake_leaves_room_for_an_indexed_recheck() {
    let f = Fixture::new(1).await;
    query::serving(&f).await;
    sqlx::query("UPDATE memory_embedding_pending SET state='indexed',available_at=now()")
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO memory_embedding_pending(binding_id,item_id,item_revision,available_at) SELECT $1,'new-'||n,1,now()-interval '1 day' FROM generate_series(1,40) n")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.service.advance_continuous().await.unwrap();
    let due: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_embedding_pending WHERE state='indexed' AND available_at<=now()")
        .fetch_one(&f.pool).await.unwrap();
    assert_eq!(due, 0);
}

#[tokio::test]
async fn health_sweep_excludes_over_limit_sources_instead_of_retrying_capacity() {
    let f = Fixture::new(1).await;
    query::serving(&f).await;
    let item = edit(&f, "Memory with more sources than one index job can admit.").await;
    sqlx::query(
        "INSERT INTO memory_item_sources(tenant_id,item_id,id,incarnation_id)
        SELECT $1,$2,'extra-'||n,gen_random_uuid() FROM generate_series(1,117) n",
    )
    .bind(f.scope.tenant_id)
    .bind(&item)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE memory_embedding_pending SET first_pending_at=now()-interval '2 days',reason='capacity' WHERE item_id=$1")
        .bind(&item).execute(&f.pool).await.unwrap();
    let before = f.ok("GET", "/status", 0, Value::Null).await;
    assert_eq!(
        before["continuous_indexing"]["states"][0]["over_one_day"],
        1
    );
    f.service.advance_continuous().await.unwrap();
    let after = f.ok("GET", "/status", 0, Value::Null).await;
    let row = &after["continuous_indexing"]["states"][0];
    assert_eq!(row["state"], "excluded");
    assert_eq!(row["reason"], "source_limit");
    assert_eq!(row["count"], 1);
    assert_eq!(row["over_one_day"], 0);
}

#[tokio::test]
async fn continuous_quota_refusal_waits_for_recovery_then_indexes_once() {
    let f = Fixture::new(1).await;
    let (reference, space) = query::serving(&f).await;
    edit(&f, "Print the short label for a draft.").await;
    f.fake.behavior.store(1, Ordering::SeqCst);
    f.service.advance_continuous().await.unwrap();
    f.drain().await;
    let calls = f.fake.calls.load(Ordering::SeqCst);
    f.fake.behavior.store(0, Ordering::SeqCst);
    let wake = || async {
        sqlx::query("UPDATE memory_embedding_pending SET available_at=now(),last_failure_at=now()-interval '1 hour'")
            .execute(&f.pool).await.unwrap();
        f.service.advance_continuous().await.unwrap();
        f.drain().await;
    };
    // A success before the refusal proves nothing. No hourly probes.
    wake().await;
    wake().await;
    let reason: String = sqlx::query_scalar("SELECT reason FROM memory_embedding_pending")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(reason, "quota");
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls);
    assert_eq!(pending_state(&f).await, ("failed".into(), 1));
    // Older failures have the same durable evidence even after cache loss.
    sqlx::query("DELETE FROM memory_embedding_pending")
        .execute(&f.pool)
        .await
        .unwrap();
    f.providers
        .query_embedding(&reference, &space, "synthetic recovery")
        .await
        .unwrap();
    wake().await;
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls + 1);
    wake().await;
    wake().await;
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls + 2);
    assert_eq!(count(&f).await, 1);
    assert_eq!(pending_state(&f).await.0, "indexed");
}

#[tokio::test]
async fn continuous_quota_refusal_cannot_override_a_missing_or_successful_effect() {
    let f = Fixture::new(1).await;
    let (reference, space) = query::serving(&f).await;
    edit(&f, "Apply the saved layout to the next chart.").await;
    f.fake.behavior.store(1, Ordering::SeqCst);
    f.service.advance_continuous().await.unwrap();
    f.drain().await;
    f.fake.behavior.store(0, Ordering::SeqCst);
    f.providers
        .query_embedding(&reference, &space, "other successful call")
        .await
        .unwrap();
    let calls = f.fake.calls.load(Ordering::SeqCst);
    let job: Uuid = sqlx::query_scalar("SELECT w.job_id FROM memory_embedding_pending p JOIN memory_embedding_work w ON w.reindex_id=p.reindex_id")
        .fetch_one(&f.pool).await.unwrap();
    let success: Uuid = sqlx::query_scalar(
        "SELECT id FROM memory_provider_usage WHERE purpose='recall' AND state='succeeded'",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO memory_job_effects(job_id,checkpoint,effect_id,state) VALUES($1,99,gen_random_uuid(),'dispatching')")
        .bind(job).execute(&f.pool).await.unwrap();
    for acknowledged in [false, true] {
        if acknowledged {
            sqlx::query("UPDATE memory_job_effects SET effect_id=$2,state='acknowledged' WHERE job_id=$1 AND checkpoint=99")
                .bind(job).bind(success).execute(&f.pool).await.unwrap();
        }
        sqlx::query("UPDATE memory_embedding_pending SET state='failed',available_at=now(),last_failure_at=now()-interval '1 hour'")
            .execute(&f.pool).await.unwrap();
        f.service.advance_continuous().await.unwrap();
        f.drain().await;
        let reason: String = sqlx::query_scalar("SELECT reason FROM memory_embedding_pending")
            .fetch_one(&f.pool)
            .await
            .unwrap();
        assert_eq!(reason, "outcome_unknown");
        assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls);
        assert_eq!(count(&f).await, 0);
    }
}
