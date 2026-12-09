use super::*;
use crate::memory::store::items::AuthoritySelection;
use base64::{engine::general_purpose::STANDARD, Engine};
#[tokio::test]
async fn optional_cloud_embedding_uses_exact_native_space_and_keeps_quality_gate() {
    if skip() {
        return;
    }
    let mut f = Fixture::new().await;
    let space = f.enable_embeddings().await;
    let job = f.submit(Options::default()).await;
    f.drain().await;
    assert_eq!(f.state(job).await.0, "succeeded");
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 3);
    let payload: Value = sqlx::query_scalar("SELECT payload FROM memory_consolidation_decisions")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(payload["embedding"]["space"], json!(space));
    assert_eq!(
        STANDARD
            .decode(payload["embedding"]["native_f64_le"].as_str().unwrap())
            .unwrap()
            .len(),
        256 * 8
    );
    *f.fake.facts.lock().unwrap() = json!({"facts":[fact_with("Alternate phrasing", "Run memory fixtures on a throwaway database, separate from the shared service.")]});
    let job = f.submit(Options::default()).await;
    f.drain().await;
    assert_eq!(f.state(job).await.0, "succeeded");
    // Identical fake vectors are not proof of identical assertions.
    assert_eq!(f.count("memory_write_candidates").await, 2);
    assert_eq!(f.count("memory_item_versions").await, 2);
    assert_eq!(f.count("memory_consolidation_decisions").await, 2);
}
#[tokio::test]
async fn stale_space_and_invalid_native_dimension_fail_without_hash_fallback() {
    if skip() {
        return;
    }
    for stale in [false, true] {
        let mut f = Fixture::new().await;
        f.enable_embeddings().await;
        let job = f.submit(Options::default()).await;
        f.worker.run_one().await.unwrap();
        f.worker.run_one().await.unwrap();
        if stale {
            sqlx::query("UPDATE memory_embedding_reads SET space_id=NULL WHERE binding_id=$1")
                .bind(f.scope.binding_id)
                .execute(&f.pool)
                .await
                .unwrap();
        } else {
            f.fake.behavior.store(3, Ordering::SeqCst);
        }
        f.worker.run_one().await.unwrap();
        assert_eq!(f.count("memory_write_candidates").await, 0);
        assert_eq!(
            f.state(job).await.1.as_deref(),
            Some(if stale { "policy" } else { "permanent" })
        );
        assert_eq!(
            f.fake.calls.load(Ordering::SeqCst),
            if stale { 2 } else { 3 }
        );
    }
}

#[tokio::test]
async fn resumed_hashing_job_cannot_change_to_native_comparison() {
    if skip() {
        return;
    }
    let mut f = Fixture::new().await;
    f.enable_embeddings().await;
    let mut hashing = f.service.clone();
    hashing.embedding = None;
    let mut registry = registry::Registry::default();
    jobs::processing::register(&mut registry);
    hashing.register(&mut registry).unwrap();
    let original = jobs::Worker::new(f.pool.clone(), AuthoritySelection::OwnedFixture, registry);
    let job = f.submit(Options::default()).await;
    original.run_one().await.unwrap();
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 1);
    // A new worker has the same admission and checkpoint, but a different
    // comparison mode. It must fail before quality or embedding inference.
    f.worker.run_one().await.unwrap();
    assert_eq!(
        f.state(job).await,
        ("failed".into(), Some("permanent".into()))
    );
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 1);
    assert_eq!(f.count("memory_write_candidates").await, 0);
}

#[tokio::test]
async fn expired_corpus_item_does_not_require_a_vector_or_block_native_processing() {
    if skip() {
        return;
    }
    let mut f = Fixture::new().await;
    let mut expired = f.record.clone();
    expired.kind = "semantic".into();
    expired.expires_at = Some(formatted(
        OffsetDateTime::now_utc() - time::Duration::hours(1),
    ));
    f.add(expired).await;
    f.enable_embeddings().await;
    let job = f.submit(Options::default()).await;
    f.drain().await;
    assert_eq!(f.state(job).await.0, "succeeded");
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 3);
    assert_eq!(f.count("memory_write_candidates").await, 1);
}
