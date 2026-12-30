use super::races::provider;
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use timing::{Stage, TEST_STAGE};

#[tokio::test]
async fn candidate_readmission_retries_once_and_keeps_the_asked_retry_stable() {
    check_retry(false, Stage::CandidateReadmission, false).await;
    check_retry(false, Stage::CandidateReadmission, true).await;
}

#[tokio::test]
async fn task_start_candidate_readmission_keeps_the_retry_stable() {
    check_retry(true, Stage::CandidateReadmission, true).await;
}

#[tokio::test]
async fn cached_rerank_delivers_inside_the_retry_transaction() {
    check_retry(false, Stage::PostRerankAuthorization, true).await;
}

async fn check_retry(automatic: bool, change_at: Stage, repeated: bool) {
    let mut f = fixture().await;
    provider(&mut f, false, false).await;
    if change_at == Stage::PostRerankAuthorization {
        let mut record = f.record.clone();
        record.id = "mem_second".into();
        record.lineage_id = Uuid::new_v4();
        let mut second = version(record);
        second.sources[0].id = "source-second".into();
        import(&f, vec![second]).await.unwrap();
    }
    let pool = f.pool.clone();
    let binding = f.scope.binding_id;
    let hits = Arc::new(AtomicUsize::new(0));
    let count = hits.clone();
    let hook = Arc::new(move |stage| {
        let pool = pool.clone();
        let count = count.clone();
        Box::pin(async move {
            if stage == change_at && (count.fetch_add(1, Ordering::SeqCst) == 0 || repeated) {
                if count.load(Ordering::SeqCst) == 2 {
                    // A second writer races the final attempt. It can
                    // advance again as soon as delivery releases its fence.
                    let error = sqlx::query("SELECT 1 FROM memory_item_store_state WHERE binding_id=$1 FOR UPDATE NOWAIT")
                            .bind(binding).fetch_one(&pool).await.unwrap_err();
                    assert_eq!(
                        error.as_database_error().unwrap().code().as_deref(),
                        Some("55P03")
                    );
                    return;
                }
                // The first candidate read allows a real writer to finish.
                // EX-295: a moved number alone no longer causes the second
                // attempt whose lock is checked above, so this is a real change:
                // a rebuilt vector. It moves the number too, through a trigger,
                // and the memory is still delivered.
                sqlx::query("UPDATE memory_retrieval_vectors SET embedding=ARRAY[0.99,0.1]::double precision[] WHERE tenant_id=(SELECT tenant_id FROM memory_item_versions WHERE binding_id=$1 LIMIT 1)")
                        .bind(binding).execute(&pool).await.unwrap();
            }
        }) as std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
    });
    let _clock = timing::test_clock::pause().await;
    let result = TEST_STAGE
        .scope(
            hook,
            f.retrieval.recall(&f.scope, &f.fence, query(), automatic),
        )
        .await;
    tokio::time::resume();
    let reply = result.unwrap();
    assert_eq!(reply["semantic_available"], true);
    assert!(!reply["items"].as_array().unwrap().is_empty());
    let current: i64 = sqlx::query_scalar(
        "SELECT snapshot_revision FROM memory_item_store_state WHERE binding_id=$1",
    )
    .bind(binding)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(reply["snapshot"]["source_revision"], current);
    let timing: Value =
        sqlx::query_scalar("SELECT timing FROM memory_recall_observations WHERE binding_id=$1")
            .bind(binding)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(timing["attempts"], 2);
    assert_eq!(timing["detail"]["changes"]["corpus"], 1);
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    let receipts: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_receipts WHERE binding_id=$1")
            .bind(binding)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(receipts, 1);
}

#[tokio::test]
async fn unavailable_asked_repository_search_counts_as_partial() {
    let f = fixture().await;
    for (reply, expected) in [
        (json!({"repo_passages":[]}), ("succeeded", None)),
        (
            json!({"repo_status":"unavailable"}),
            ("degraded", Some("repository_unavailable")),
        ),
        (
            json!({"repo_status":"unavailable","degraded":true,"degradation":{"reason":"busy"}}),
            ("degraded", Some("busy")),
        ),
    ] {
        let id = f
            .retrieval
            .observe_start(&f.scope, &f.fence, &query(), false, 30000)
            .await
            .unwrap();
        f.retrieval.observe_end(id, &Ok(reply), &json!({})).await;
        let (outcome, class): (String, Option<String>) = sqlx::query_as(
            "SELECT outcome,failure_class FROM memory_recall_observations WHERE id=$1",
        )
        .bind(id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        assert_eq!((outcome.as_str(), class.as_deref()), expected);
    }
}
