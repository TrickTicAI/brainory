//! Exercise the real leaf deadline with a caller-controlled Tokio clock.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

pub(in crate::memory::jobs) struct SlowCommit {
    inner: Arc<dyn Handler>,
    pub remaining: AtomicUsize,
}

#[async_trait::async_trait]
impl Handler for SlowCommit {
    async fn execute(&self, ctx: &Context, payload: &Value) -> std::result::Result<Step, Failure> {
        self.inner.execute(ctx, payload).await
    }

    async fn commit(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        reference: &Reference,
        result: &Value,
    ) -> Result<()> {
        self.inner.commit(tx, reference, result).await?;
        if self
            .remaining
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            // Only advance after real leaf writes, so rollback is exercised.
            tokio::time::advance(std::time::Duration::from_secs(6)).await;
            std::future::pending::<()>().await;
        }
        Ok(())
    }
}

pub(in crate::memory::jobs) fn inject(worker: &mut Worker) -> Arc<SlowCommit> {
    let slow = Arc::new(SlowCommit {
        inner: worker.registry.get("memory.consolidate").unwrap().1.clone(),
        remaining: AtomicUsize::new(1),
    });
    let mut registry = match worker.registry.context() {
        Some(context) => registry::Registry::for_context(context.clone()),
        None => registry::Registry::default(),
    };
    registry.sources = worker.registry.sources.clone();
    for kind in worker.registry.available() {
        let (descriptor, handler) = worker.registry.get(kind).unwrap();
        let handler: Arc<dyn Handler> = if kind == "memory.consolidate" {
            slow.clone()
        } else {
            handler.clone()
        };
        registry.register(*descriptor, handler).unwrap();
    }
    worker.registry = Arc::new(registry);
    slow
}

#[tokio::test]
async fn leaf_timeout_rolls_back_and_requeues_before_run_one_returns() {
    for exhausted in [false, true] {
        let f = fixture().await;
        sqlx::query("CREATE TABLE worker_test_effects(step bigint PRIMARY KEY)")
            .execute(&f.pool)
            .await
            .unwrap();
        let mut w = worker(f.pool.clone(), Arc::new(queue::Checkpoint));
        let slow = inject(&mut w);
        let receipt = w.submit(request(&f)).await.unwrap();
        if exhausted {
            sqlx::query("UPDATE memory_jobs SET max_attempts=1 WHERE id=$1")
                .bind(receipt.id)
                .execute(&f.pool)
                .await
                .unwrap();
        }
        let clock = crate::memory::retrieval::timing::test_clock::pause().await;
        assert!(w.run_one().await.unwrap());
        tokio::time::resume();
        drop(clock);
        assert_eq!(slow.remaining.load(Ordering::SeqCst), 0);
        let row: (String, String, i64, i32, bool, bool) = sqlx::query_as(
            "SELECT state,reason,checkpoint,attempts,lease IS NULL AND lease_until IS NULL,payload IS NOT NULL AND reference IS NOT NULL FROM memory_jobs WHERE id=$1")
            .bind(receipt.id).fetch_one(&f.pool).await.unwrap();
        assert_eq!(
            row,
            (
                if exhausted { "failed" } else { "queued" }.into(),
                if exhausted {
                    "retry_exhausted"
                } else {
                    "timeout"
                }
                .into(),
                0,
                1,
                true,
                true,
            )
        );
        let effects: i64 = sqlx::query_scalar("SELECT count(*) FROM worker_test_effects")
            .fetch_one(&f.pool)
            .await
            .unwrap();
        assert_eq!(effects, 0, "cancelled leaf writes must roll back");
        if exhausted {
            assert!(!w.run_one().await.unwrap());
            continue;
        }
        // Advance only backoff, never lease expiry. The next claim succeeds
        // because run_one already released ownership in the failed attempt.
        sqlx::query("UPDATE memory_jobs SET available_at=clock_timestamp() WHERE id=$1")
            .bind(receipt.id)
            .execute(&f.pool)
            .await
            .unwrap();
        assert!(w.run_one().await.unwrap());
        assert!(w.run_one().await.unwrap());
        assert_eq!(
            w.status(&f.scope, &f.fence, receipt.id)
                .await
                .unwrap()
                .state,
            "succeeded"
        );
        let effects: Vec<i64> =
            sqlx::query_scalar("SELECT step FROM worker_test_effects ORDER BY step")
                .fetch_all(&f.pool)
                .await
                .unwrap();
        assert_eq!(effects, vec![0, 1], "each checkpoint commits exactly once");
    }
}

/// EX-228: a lock wait while saving a step (a storage error from the leaf
/// commit) is retried within the same claim. It used to leave the job running
/// until its lease ran out, which used up one of its attempts.
struct LockedCommit {
    remaining: AtomicUsize,
}
#[async_trait::async_trait]
impl Handler for LockedCommit {
    async fn execute(&self, c: &Context, v: &Value) -> std::result::Result<Step, Failure> {
        queue::Checkpoint.execute(c, v).await
    }
    async fn commit(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        r: &Reference,
        v: &Value,
    ) -> Result<()> {
        queue::Checkpoint.commit(tx, r, v).await?;
        if self
            .remaining
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            // As a lock timeout reports it, after the leaf already wrote.
            return Err(Error::Transient);
        }
        Ok(())
    }
}

#[tokio::test]
async fn a_lock_wait_while_saving_is_retried_within_the_claim() {
    for (locked, state, reason, attempts) in
        [(2, "queued", None, 0), (3, "queued", Some("transient"), 1)]
    {
        let f = fixture().await;
        sqlx::query("CREATE TABLE worker_test_effects(step bigint PRIMARY KEY)")
            .execute(&f.pool)
            .await
            .unwrap();
        let handler = Arc::new(LockedCommit {
            remaining: AtomicUsize::new(locked),
        });
        let w = worker(f.pool.clone(), handler.clone());
        let receipt = w.submit(request(&f)).await.unwrap();
        assert!(w.run_one().await.unwrap());
        assert_eq!(handler.remaining.load(Ordering::SeqCst), 0);
        let row: (String, Option<String>, i64, i32, bool) = sqlx::query_as(
            "SELECT state,reason,checkpoint,attempts,lease IS NULL FROM memory_jobs WHERE id=$1",
        )
        .bind(receipt.id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        // Two failed tries: the third commits checkpoint 0. Three: the failure
        // is recorded at once (lease released), not left to lease expiry.
        let checkpoint = if locked < 3 { 1 } else { 0 };
        assert_eq!(
            row,
            (
                state.into(),
                reason.map(String::from),
                checkpoint,
                attempts,
                true
            )
        );
        let effects: Vec<i64> = sqlx::query_scalar("SELECT step FROM worker_test_effects")
            .fetch_all(&f.pool)
            .await
            .unwrap();
        assert_eq!(effects, if locked < 3 { vec![0] } else { vec![] });
    }
}
