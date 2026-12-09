use super::*;
use crate::memory::retrieval::timing::{self, Stage, TEST_STAGE};
use std::time::Duration;

#[tokio::test]
async fn mem126_embedding_receipt_and_verification_share_stage_deadline() {
    for stage in [Stage::EmbeddingReceipt, Stage::EmbeddingVerification] {
        let f = Fixture::new(1).await;
        let (r, space) = super::query::serving(&f).await;
        if stage == Stage::EmbeddingReceipt {
            f.fake.behavior.store(2, Ordering::SeqCst);
        }
        let before = f.fake.calls.load(Ordering::SeqCst);
        let entered = Arc::new(tokio::sync::Notify::new());
        let signal = entered.clone();
        let hook = Arc::new(move |at| {
            let signal = signal.clone();
            Box::pin(async move {
                if at == stage {
                    signal.notify_one();
                    std::future::pending::<()>().await;
                }
            }) as std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
        });
        let _clock = timing::test_clock::pause().await;
        let call = TEST_STAGE.scope(
            hook,
            f.providers
                .query_embedding_bounded(&r, &space, "synthetic bounded finalization", 500),
        );
        let drive = async {
            entered.notified().await;
            tokio::time::advance(Duration::from_millis(1001)).await;
        };
        let (result, ()) = tokio::join!(
            tokio::time::timeout(Duration::from_millis(1000), call),
            drive
        );
        tokio::time::resume();
        assert!(
            matches!(result, Ok(Err(_))),
            "post-dispatch stage escaped original budget"
        );
        assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 1);
        // A timed-out verification must not populate the positive cache.
        f.fake.behavior.store(0, Ordering::SeqCst);
        f.providers
            .query_embedding(&r, &space, "synthetic bounded finalization")
            .await
            .unwrap();
        assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 2);
    }
}

#[tokio::test]
async fn mem126_cancelled_dispatch_keeps_unknown_receipt_when_sql_is_locked() {
    let f = Fixture::new(1).await;
    let (r, space) = super::query::serving(&f).await;
    f.fake.behavior.store(3, Ordering::SeqCst);
    let before = f.fake.calls.load(Ordering::SeqCst);
    let lock = Arc::new(tokio::sync::Mutex::new(None));
    let held = lock.clone();
    let pool = f.pool.clone();
    let entered = Arc::new(tokio::sync::Notify::new());
    let signal = entered.clone();
    let hook = Arc::new(move |at| {
        let (held, pool, signal) = (held.clone(), pool.clone(), signal.clone());
        Box::pin(async move {
            if at == Stage::EmbeddingReceipt {
                let mut tx = pool.begin().await.unwrap();
                sqlx::query("LOCK TABLE memory_provider_usage IN ACCESS EXCLUSIVE MODE")
                    .execute(&mut *tx)
                    .await
                    .unwrap();
                *held.lock().await = Some(tx);
                signal.notify_one();
            }
        }) as std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
    });
    let _clock = timing::test_clock::pause().await;
    let call = TEST_STAGE.scope(
        hook,
        f.providers
            .query_embedding_bounded(&r, &space, "synthetic locked accounting", 500),
    );
    let drive = async {
        f.fake.started.notified().await;
        tokio::time::advance(Duration::from_millis(451)).await;
        entered.notified().await;
        tokio::time::advance(Duration::from_millis(1001)).await;
    };
    let (result, ()) = tokio::join!(
        tokio::time::timeout(Duration::from_millis(1000), call),
        drive
    );
    tokio::time::resume();
    lock.lock().await.take().unwrap().rollback().await.unwrap();
    assert!(matches!(
        result,
        Ok(Err(crate::memory::providers::registry::Error::Timeout))
    ));
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 1);
    let state: String = sqlx::query_scalar(
        "SELECT state FROM memory_provider_usage WHERE binding_id=$1 AND purpose='recall'",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(
        state, "dispatched",
        "unsettled work must not be invented success or zero cost"
    );
}
