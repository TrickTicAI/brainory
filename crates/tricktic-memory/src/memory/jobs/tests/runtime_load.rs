//! EX-96: real PostgreSQL contention and lease recovery, no live providers.
use super::*;
use std::time::{Duration, Instant};

#[tokio::test]
async fn shared_recalls_and_job_gates_do_not_serialize_on_store_state() {
    let f = fixture().await;
    let held = f
        .store
        .access(&f.scope, &f.fence, "recall", false)
        .await
        .unwrap();
    // Each access used to wait behind the same FOR UPDATE row. The writer
    // remains exclusive: it must not cross a read's delivery fence.
    let mut observations = Vec::new();
    let started = Instant::now();
    let job = tokio::time::timeout(Duration::from_secs(1), f.worker.submit(request(&f))).await;
    println!(
        "MEM96_LOCK_WAIT purpose=job_submission waited_ms={} blocked={}",
        started.elapsed().as_millis(),
        job.is_err()
    );
    observations.push(("job_submission", job.is_err(), false));
    for (purpose, capability, write) in [
        ("recall", "recall", false),
        ("inspection", "memory.inspect", false),
        ("writer", "remember", true),
    ] {
        let started = Instant::now();
        let access = tokio::time::timeout(
            Duration::from_millis(300),
            f.store.access(&f.scope, &f.fence, capability, write),
        )
        .await;
        println!(
            "MEM96_LOCK_WAIT purpose={purpose} waited_ms={} blocked={}",
            started.elapsed().as_millis(),
            access.is_err()
        );
        observations.push((purpose, access.is_err(), write));
        if let Ok(a) = access {
            a.unwrap().commit().await.unwrap();
        }
    }
    held.commit().await.unwrap();
    for (purpose, blocked, expected) in observations {
        assert_eq!(blocked, expected, "access purpose {purpose}");
    }
    job.unwrap().unwrap();
    let claim = tokio::time::timeout(Duration::from_secs(1), f.worker.claim())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    f.worker.execute(claim).await.unwrap();
}

#[tokio::test]
async fn transient_gate_contention_requeues_payload_then_real_policy_scrubs_it() {
    let f = fixture().await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .after_connect(|connection, _| {
            Box::pin(async move {
                sqlx::query("SET lock_timeout='100ms'")
                    .execute(connection)
                    .await?;
                Ok(())
            })
        })
        .connect(f._scratch.url())
        .await
        .unwrap();
    let w = worker(pool.clone(), Arc::new(Success));
    let queued = w.submit(request(&f)).await.unwrap();
    let running = w.submit(request(&f)).await.unwrap();
    let c = w.claim().await.unwrap().unwrap();
    let mut blocker = f.pool.begin().await.unwrap();
    sqlx::query("SELECT binding_id FROM memory_item_store_state WHERE binding_id=$1 FOR UPDATE")
        .bind(f.scope.binding_id)
        .execute(&mut *blocker)
        .await
        .unwrap();
    // Execute-time gate contention must not become a policy cancellation.
    w.execute(c).await.unwrap();
    // Claim-time gate contention must not permanently quarantine work either.
    assert!(w.claim().await.unwrap().is_none());
    blocker.rollback().await.unwrap();
    let rows: Vec<(String, String, bool, bool, f64)> = sqlx::query_as(
        "SELECT state,reason,payload IS NOT NULL,reference IS NOT NULL,extract(epoch FROM available_at-clock_timestamp())::float8 FROM memory_jobs ORDER BY id")
        .fetch_all(&f.pool).await.unwrap();
    assert_eq!(rows.len(), 2);
    for (state, reason, payload, reference, delay) in rows {
        assert_eq!(state, "queued");
        assert_eq!(reason, "transient");
        assert!(payload && reference);
        assert!(delay > 0.0 && delay <= 300.0);
    }
    sqlx::query("UPDATE memory_jobs SET available_at=clock_timestamp()")
        .execute(&f.pool)
        .await
        .unwrap();
    w.run_one().await.unwrap();
    w.run_one().await.unwrap();
    for id in [queued.id, running.id] {
        assert_eq!(
            w.status(&f.scope, &f.fence, id).await.unwrap().state,
            "succeeded"
        );
    }
    let denied = w.submit(request(&f)).await.unwrap();
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(f.grant)
        .execute(&f.pool)
        .await
        .unwrap();
    w.sweep().await.unwrap();
    let row: (String, bool, bool) = sqlx::query_as(
        "SELECT state,payload IS NULL,reference IS NULL FROM memory_jobs WHERE id=$1",
    )
    .bind(denied.id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(row, ("cancelled".into(), true, true));
    pool.close().await;
}

struct Interrupted {
    entered: tokio::sync::Notify,
}
#[async_trait::async_trait]
impl Handler for Interrupted {
    async fn execute(&self, _: &Context, _: &Value) -> std::result::Result<Step, Failure> {
        self.entered.notify_one();
        std::future::pending().await
    }
    async fn commit(
        &self,
        _: &mut Transaction<'static, Postgres>,
        _: &Reference,
        _: &Value,
    ) -> Result<()> {
        panic!("interrupted generation cannot commit")
    }
}

#[tokio::test]
async fn generation_crash_recovers_with_natural_lease_expiry_and_one_commit() {
    let f = fixture().await;
    sqlx::query("CREATE TABLE worker_test_effects(step bigint PRIMARY KEY)")
        .execute(&f.pool)
        .await
        .unwrap();
    let handler = Arc::new(Interrupted {
        entered: tokio::sync::Notify::new(),
    });
    let w = worker(f.pool.clone(), handler.clone());
    let receipt = w.submit(request(&f)).await.unwrap();
    // Exercise a later retry too: the old exponential expiry backoff alone
    // could exceed the 120s recovery objective on this attempt.
    sqlx::query("UPDATE memory_jobs SET attempts=5,max_attempts=8 WHERE id=$1")
        .bind(receipt.id)
        .execute(&f.pool)
        .await
        .unwrap();
    let claim = w.claim().await.unwrap().unwrap();
    let stale = Claim {
        id: claim.id,
        token: claim.token,
        checkpoint: claim.checkpoint,
        attempt: claim.attempt,
        submission: claim.submission.clone(),
    };
    let task = tokio::spawn(async move { w.execute(claim).await });
    handler.entered.notified().await;
    // Let at least one renewal happen, then kill the future as process loss
    // would. No rewriting lease_until/available_at in this recovery test.
    tokio::time::sleep(Duration::from_secs(12)).await;
    let remaining: f64 = sqlx::query_scalar("SELECT extract(epoch FROM lease_until-clock_timestamp())::float8 FROM memory_jobs WHERE id=$1")
        .bind(receipt.id).fetch_one(&f.pool).await.unwrap();
    assert!(
        remaining > 20.0 && remaining <= 30.0,
        "renewable lease: {remaining}"
    );
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let restarted = worker(f.pool.clone(), Arc::new(queue::Checkpoint));
    let start = Instant::now();
    tokio::time::timeout(Duration::from_secs(90), async {
        loop {
            restarted.run_one().await.unwrap();
            if restarted
                .status(&f.scope, &f.fence, receipt.id)
                .await
                .unwrap()
                .state
                == "succeeded"
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .unwrap();
    println!("MEM96_RECOVERY seconds={}", start.elapsed().as_secs_f64());
    assert!(restarted.execute(stale).await.is_err());
    let effects: Vec<i64> =
        sqlx::query_scalar("SELECT step FROM worker_test_effects ORDER BY step")
            .fetch_all(&f.pool)
            .await
            .unwrap();
    assert_eq!(effects, vec![0, 1]);
}

struct CommitOnce {
    entered: tokio::sync::Notify,
    executions: std::sync::atomic::AtomicU64,
}
#[async_trait::async_trait]
impl Handler for CommitOnce {
    async fn execute(&self, ctx: &Context, _: &Value) -> std::result::Result<Step, Failure> {
        self.executions
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.entered.notify_one();
        Ok(Step {
            done: true,
            result: serde_json::json!(ctx.job_id()),
        })
    }
    async fn commit(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        _: &Reference,
        value: &Value,
    ) -> Result<()> {
        let id: Uuid = serde_json::from_value(value.clone())?;
        sqlx::query("INSERT INTO worker_test_commits(id) VALUES($1)")
            .bind(id)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }
}

#[tokio::test]
async fn job_commit_retries_without_lock_queue_and_revocation_still_wins() {
    for revoke in [false, true] {
        let f = fixture().await;
        sqlx::query("CREATE TABLE worker_test_commits(id uuid PRIMARY KEY)")
            .execute(&f.pool)
            .await
            .unwrap();
        let handler = Arc::new(CommitOnce {
            entered: tokio::sync::Notify::new(),
            executions: Default::default(),
        });
        let w = worker(f.pool.clone(), handler.clone());
        let receipt = w.submit(request(&f)).await.unwrap();
        let claim = w.claim().await.unwrap().unwrap();
        let held = f
            .store
            .access(&f.scope, &f.fence, "recall", false)
            .await
            .unwrap();
        let executor = w.clone();
        let task = tokio::spawn(async move { executor.execute(claim).await });
        handler.entered.notified().await;
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(
            !task.is_finished(),
            "retain the computed step while a reader delivers"
        );
        let waiting: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_locks l JOIN pg_stat_activity a ON a.pid=l.pid WHERE a.datname=current_database() AND NOT l.granted")
            .fetch_one(&f.pool).await.unwrap();
        assert_eq!(
            waiting, 0,
            "job admission must not queue an exclusive row lock behind recalls"
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM worker_test_commits")
                .fetch_one(&f.pool)
                .await
                .unwrap(),
            0
        );
        let revocation = if revoke {
            let pool = f.pool.clone();
            let grant = f.grant;
            Some(tokio::spawn(async move {
                sqlx::query(
                    "UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE id=$1",
                )
                .bind(grant)
                .execute(&pool)
                .await
                .unwrap();
            }))
        } else {
            None
        };
        if let Some(task) = &revocation {
            // Wait until the revocation is actually queued behind the reader; a
            // fixed delay let a loaded host commit the reader first.
            tokio::time::timeout(Duration::from_secs(10), async {
                while sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pg_locks l JOIN pg_stat_activity a ON a.pid=l.pid WHERE a.datname=current_database() AND NOT l.granted")
                    .fetch_one(&f.pool).await.unwrap() == 0
                {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("revocation queues behind the admitted reader");
            assert!(
                !task.is_finished(),
                "revocation waits for the admitted reader"
            );
        }
        held.commit().await.unwrap();
        if let Some(task) = revocation {
            tokio::time::timeout(Duration::from_secs(3), task)
                .await
                .unwrap()
                .unwrap();
        }
        let result = tokio::time::timeout(Duration::from_secs(3), task)
            .await
            .unwrap()
            .unwrap();
        let (state, payload_cleared): (String, bool) =
            sqlx::query_as("SELECT state,payload IS NULL FROM memory_jobs WHERE id=$1")
                .bind(receipt.id)
                .fetch_one(&f.pool)
                .await
                .unwrap();
        let effects: i64 = sqlx::query_scalar("SELECT count(*) FROM worker_test_commits")
            .fetch_one(&f.pool)
            .await
            .unwrap();
        if revoke {
            assert!(matches!(
                result,
                Err(Error::Denied | Error::NotFound | Error::Conflict)
            ));
            assert_eq!(state, "cancelled");
            assert_eq!(
                effects, 0,
                "a queued policy fence wins before any content commit"
            );
        } else {
            result.unwrap();
            assert_eq!(state, "succeeded");
            assert_eq!(effects, 1);
            assert!(!w.run_one().await.unwrap());
        }
        assert!(payload_cleared);
        assert_eq!(
            handler
                .executions
                .load(std::sync::atomic::Ordering::Relaxed),
            1,
            "admission retry cannot redispatch the handler"
        );
    }
}
