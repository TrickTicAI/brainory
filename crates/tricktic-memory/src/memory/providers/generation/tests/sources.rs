use super::*;
use fixture::Fixture;
use std::sync::atomic::AtomicBool;
// Simulates a qualified capture-family port: disabled intervals remain ineligible
// even when the model returns later. No live session/capture data is read.
struct CaptureFence {
    allowed: AtomicBool,
    checks: AtomicUsize,
}
#[async_trait::async_trait]
impl crate::memory::ports::Sources for CaptureFence {
    async fn validate(
        &self,
        _: &mut sqlx::Transaction<'static, sqlx::Postgres>,
        r: &Reference,
        source: &SourceRef,
    ) -> jobs::Result<()> {
        self.checks.fetch_add(1, Ordering::SeqCst);
        if !self.allowed.load(Ordering::SeqCst)
            || r.purpose != Purpose::Learning
            || source.family != "capture"
        {
            return Err(jobs::Error::Denied);
        }
        Ok(())
    }
}
#[tokio::test]
async fn qualified_capture_disabled_interval_rejects_input_and_late_response() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let mut f = Fixture::new().await;
    f.configure().await;
    let port = Arc::new(CaptureFence {
        allowed: AtomicBool::new(false),
        checks: AtomicUsize::new(0),
    });
    f.service = f.service.clone().with_generation_sources(BTreeMap::from([(
        "capture".into(),
        port.clone() as Arc<dyn crate::memory::ports::Sources>,
    )]));
    let mut registry = f.registry(None);
    registry.source("capture", port.clone()).unwrap();
    let worker = jobs::Worker::new(f.pool.clone(), AuthoritySelection::OwnedFixture, registry);
    let mut reference = f.reference();
    reference.sources[0].family = "capture".into();
    let mut input = Submission {
        version: VERSION,
        kind: "memory.consolidate".into(),
        reference,
        idempotency_key: Uuid::new_v4(),
        payload: json!({"requests":[synthetic(Mode::Distill)]}),
    };
    let before = f.server.calls.load(Ordering::SeqCst);
    assert_eq!(
        worker.submit(input.clone()).await.err(),
        Some(jobs::Error::Denied)
    );
    assert_eq!(f.server.calls.load(Ordering::SeqCst), before);
    port.allowed.store(true, Ordering::SeqCst);
    input.idempotency_key = Uuid::new_v4();
    let receipt = worker.submit(input).await.unwrap();
    f.server.behavior.store(4, Ordering::SeqCst);
    let executing = tokio::spawn(async move { worker.run_one().await });
    tokio::time::timeout(Duration::from_secs(2), f.server.started.notified())
        .await
        .unwrap();
    port.allowed.store(false, Ordering::SeqCst);
    let _ = tokio::time::timeout(Duration::from_secs(2), executing)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(f.committed().await, 0);
    let (state,copies):(String,i64)=sqlx::query_as("SELECT j.state,(SELECT count(*) FROM memory_provider_usage WHERE job_id=j.id AND response IS NOT NULL) FROM memory_jobs j WHERE id=$1")
        .bind(receipt.id).fetch_one(&f.pool).await.unwrap();
    assert_ne!(state, "succeeded");
    assert_eq!(copies, 0);
    assert!(port.checks.load(Ordering::SeqCst) > 4);
}
