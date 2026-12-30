use super::*;
use crate::memory::ports::{Model, Permit};
use std::{collections::BTreeSet, sync::Mutex};
struct ModelFake {
    effects: Mutex<BTreeSet<Uuid>>,
    calls: std::sync::atomic::AtomicUsize,
    fail_once: bool,
}
#[async_trait::async_trait]
impl Model for ModelFake {
    fn cloud(&self) -> bool {
        true
    }
    async fn call(
        &self,
        p: &Permit<'_>,
        _: &str,
        _: &Value,
    ) -> std::result::Result<Value, Failure> {
        assert!(p.internal);
        self.effects.lock().unwrap().insert(p.effect_id);
        let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.fail_once && call == 0 {
            Err(Failure::Transient)
        } else {
            Ok(Value::Null)
        }
    }
}
struct Calls {
    provider: Arc<ModelFake>,
}
#[async_trait::async_trait]
impl Handler for Calls {
    async fn execute(&self, c: &Context, p: &Value) -> std::result::Result<Step, Failure> {
        let result = c.model(self.provider.as_ref(), "distill", p).await?;
        Ok(Step { done: true, result })
    }
    async fn commit(
        &self,
        _: &mut Transaction<'static, Postgres>,
        _: &Reference,
        _: &Value,
    ) -> Result<()> {
        Ok(())
    }
}
async fn model_fixture(f: &Fixture, fail_once: bool) -> (Worker, Arc<ModelFake>, Submission) {
    sqlx::query("INSERT INTO memory_job_egress(binding_id,model_allowed,cloud_allowed) VALUES($1,true,true)").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    let p = Arc::new(ModelFake {
        effects: Mutex::new(BTreeSet::new()),
        calls: 0.into(),
        fail_once,
    });
    let w = worker(
        f.pool.clone(),
        Arc::new(Calls {
            provider: p.clone(),
        }),
    );
    let mut s = request(f);
    s.reference.egress_revision = 1;
    (w, p, s)
}
#[tokio::test]
async fn lost_external_ack_reuses_durable_effect_id() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let (w, p, s) = model_fixture(&f, true).await;
    let r = w.submit(s).await.unwrap();
    w.run_one().await.unwrap();
    assert!(w.status(&f.scope, &f.fence, r.id).await.unwrap().dispatched);
    sqlx::query("UPDATE memory_jobs SET available_at=clock_timestamp() WHERE id=$1")
        .bind(r.id)
        .execute(&f.pool)
        .await
        .unwrap();
    w.run_one().await.unwrap();
    assert_eq!(p.calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert_eq!(p.effects.lock().unwrap().len(), 1);
    use family::Family;
    let exported = w
        .export_effects(&f.scope, &f.fence, r.id, -1)
        .await
        .unwrap();
    assert_eq!(exported["effects"].as_array().unwrap().len(), 1);
    let jobs = w.export_page(&f.scope, &f.fence, None).await.unwrap();
    assert!(jobs["items"][0]["payload"].is_null());
    assert!(!jobs["items"][0]["reference"].is_null());
    assert_eq!(
        w.status(&f.scope, &f.fence, r.id).await.unwrap().state,
        "succeeded"
    );
}
#[tokio::test]
async fn unconfigured_egress_never_calls_model() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let (w, p, s) = model_fixture(&f, false).await;
    sqlx::query("UPDATE memory_job_egress SET cloud_allowed=false WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    let r = w.submit(s).await.unwrap();
    w.run_one().await.unwrap();
    assert_eq!(p.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(
        w.status(&f.scope, &f.fence, r.id)
            .await
            .unwrap()
            .reason
            .as_deref(),
        Some("unavailable")
    );
}
struct Pauses {
    pool: PgPool,
}
#[async_trait::async_trait]
impl Handler for Pauses {
    async fn execute(&self, c: &Context, _: &Value) -> std::result::Result<Step, Failure> {
        sqlx::query("UPDATE memory_item_store_state SET paused=true,policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1")
            .bind(c.reference().scope.binding_id)
            .execute(&self.pool)
            .await
            .unwrap();
        Ok(Step {
            done: true,
            result: Value::Null,
        })
    }
    async fn commit(
        &self,
        _: &mut Transaction<'static, Postgres>,
        _: &Reference,
        _: &Value,
    ) -> Result<()> {
        panic!("late result cannot commit")
    }
}
#[tokio::test]
async fn policy_change_between_execute_and_commit_discards_result() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let w = worker(
        f.pool.clone(),
        Arc::new(Pauses {
            pool: f.pool.clone(),
        }),
    );
    let r = w.submit(request(&f)).await.unwrap();
    assert!(w.run_one().await.is_err());
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT state FROM memory_jobs WHERE id=$1")
            .bind(r.id)
            .fetch_one(&f.pool)
            .await
            .unwrap(),
        "cancelled"
    );
}
#[tokio::test]
async fn independent_terminal_pool_remains_admitted_when_memory_pool_full() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    // Fresh one-slot pool to same scratch DB. Saturating it must not consume
    // terminal pool slots; terminal owner/session routing queries still run.
    let options = f.pool.connect_options();
    let memory = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with((*options).clone())
        .await
        .unwrap();
    let _held = memory.acquire().await.unwrap();
    let waiting =
        tokio::time::timeout(std::time::Duration::from_millis(50), memory.acquire()).await;
    assert!(waiting.is_err());
    let terminal = tokio::time::timeout(
        std::time::Duration::from_millis(500),
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM sessions").fetch_one(&f.pool),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(terminal, 0);
}
struct Sink {
    ids: Mutex<BTreeSet<Uuid>>,
    fail_once: std::sync::atomic::AtomicBool,
}
#[async_trait::async_trait]
impl crate::memory::ports::Events for Sink {
    async fn publish(&self, id: Uuid, r: &Value) -> std::result::Result<(), Failure> {
        assert!(!r.to_string().contains("owned queued payload"));
        self.ids.lock().unwrap().insert(id);
        if self
            .fail_once
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            Err(Failure::Transient)
        } else {
            Ok(())
        }
    }
}
#[tokio::test]
async fn outbox_crash_redelivers_same_receipt_and_expires_content_free_events() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    f.worker.submit(request(&f)).await.unwrap();
    let sink = Sink {
        ids: Mutex::new(BTreeSet::new()),
        fail_once: true.into(),
    };
    assert!(f.worker.flush_events(&sink).await.is_err());
    assert_eq!(f.worker.flush_events(&sink).await.unwrap(), 1);
    assert_eq!(sink.ids.lock().unwrap().len(), 1);
    assert_eq!(f.worker.flush_events(&sink).await.unwrap(), 0);
    use family::Family;
    let exported = f
        .worker
        .export_events(&f.scope, &f.fence, None)
        .await
        .unwrap();
    assert_eq!(exported["events"].as_array().unwrap().len(), 1);
}
struct BlockingModel {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
#[async_trait::async_trait]
impl Model for BlockingModel {
    fn cloud(&self) -> bool {
        false
    }
    async fn call(
        &self,
        _: &Permit<'_>,
        _: &str,
        _: &Value,
    ) -> std::result::Result<Value, Failure> {
        self.entered.notify_one();
        self.release.notified().await;
        Ok(Value::Null)
    }
}
/// The second signal holds the job between its model call and its commit.
struct BlockingCall(Arc<BlockingModel>, Arc<tokio::sync::Notify>);
#[async_trait::async_trait]
impl Handler for BlockingCall {
    async fn execute(&self, c: &Context, p: &Value) -> std::result::Result<Step, Failure> {
        let result = c.model(self.0.as_ref(), "distill", p).await?;
        self.1.notified().await;
        Ok(Step { done: true, result })
    }
    async fn commit(
        &self,
        _: &mut Transaction<'static, Postgres>,
        _: &Reference,
        _: &Value,
    ) -> Result<()> {
        panic!("policy changed before commit")
    }
}
#[tokio::test]
async fn policy_acknowledgement_serializes_with_inflight_egress() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    sqlx::query("INSERT INTO memory_job_egress(binding_id,model_allowed) VALUES($1,true)")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    let p = Arc::new(BlockingModel {
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    });
    let changed = Arc::new(tokio::sync::Notify::new());
    let w = worker(
        f.pool.clone(),
        Arc::new(BlockingCall(p.clone(), changed.clone())),
    );
    let mut s = request(&f);
    s.reference.egress_revision = 1;
    let r = w.submit(s).await.unwrap();
    let runner = tokio::spawn(async move { w.run_one().await });
    p.entered.notified().await;
    let pool = f.pool.clone();
    let binding = f.scope.binding_id;
    let changer = tokio::spawn(async move {
        sqlx::query("UPDATE memory_item_store_state SET paused=true,policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1")
            .bind(binding)
            .execute(&pool)
            .await
            .unwrap()
    });
    // Wait for PostgreSQL to confirm the policy writer is waiting on dispatch's
    // lock, rather than guessing based on thread timing.
    tokio::time::timeout(std::time::Duration::from_secs(2),async {loop {
   let waiting:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock' AND query LIKE 'UPDATE memory_item_store_state SET paused=true%')").fetch_one(&f.pool).await.unwrap();
   if waiting{break} tokio::task::yield_now().await;
 }}).await.unwrap();
    assert!(!changer.is_finished());
    p.release.notify_one();
    // Ending dispatch frees the lock for the writer and for the job's commit.
    // Let the writer finish first; on a loaded host the commit could win.
    changer.await.unwrap();
    changed.notify_one();
    assert!(runner.await.unwrap().is_err());
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT state FROM memory_jobs WHERE id=$1")
            .bind(r.id)
            .fetch_one(&f.pool)
            .await
            .unwrap(),
        "cancelled"
    );
}
