use super::{fixture::*, *};
use memory_protocol::memory::jobs::Purpose;
use std::sync::atomic::Ordering;

#[tokio::test]
async fn mem126_rerank_receipt_wait_cannot_consume_delivery_budget() {
    use crate::memory::retrieval::timing::{self, Stage, TEST_STAGE};
    use std::{sync::Arc, time::Duration};
    let (_scratch, f) = Fixture::isolated_candidates(2).await;
    f.configure().await;
    let candidates = f
        .records
        .iter()
        .map(|r| (r.id.clone(), r.revision))
        .collect::<Vec<_>>();
    let q = memory_protocol::memory::retrieval::Recall {
        query: "Synthetic deploy".into(),
        ..Default::default()
    };
    let entered = Arc::new(tokio::sync::Notify::new());
    let signal = entered.clone();
    let hook = Arc::new(move |at| {
        let signal = signal.clone();
        Box::pin(async move {
            if at == Stage::RerankReceipt {
                signal.notify_one();
                std::future::pending::<()>().await;
            }
        }) as std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
    });
    let _clock = timing::test_clock::pause().await;
    let call = TEST_STAGE.scope(
        hook,
        f.service.rank_bounded(
            &f.scope,
            &f.fence,
            &q,
            &candidates,
            Purpose::Recall,
            Budget::for_lookup(500, false),
        ),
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
        matches!(result, Ok(Err(Error::Timeout))),
        "receipt escaped original rerank deadline"
    );
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 1);
}
