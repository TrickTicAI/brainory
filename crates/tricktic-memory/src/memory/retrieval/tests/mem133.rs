//! Residual mechanisms, not a reconstruction of unrecorded native traffic.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use timing::{Stage, TEST_STAGE};

struct PendingProvider {
    embedding: bool,
    entered: tokio::sync::Notify,
    cancelled: AtomicUsize,
}
struct Dropped<'a>(&'a AtomicUsize);
impl Drop for Dropped<'_> {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}
impl PendingProvider {
    async fn pending(&self) {
        let _dropped = Dropped(&self.cancelled);
        self.entered.notify_one();
        std::future::pending::<()>().await;
    }
}
#[async_trait::async_trait]
impl provider::Provider for PendingProvider {
    fn space(&self) -> ModelSpace {
        races::space()
    }
    fn cloud(&self) -> bool {
        false
    }
    async fn embed(&self, _: &str) -> std::result::Result<provider::Embedding, ()> {
        if self.embedding {
            self.pending().await;
        }
        Ok(provider::Embedding {
            space: self.space(),
            vector: vec![1.0, 0.0],
        })
    }
    async fn rerank(
        &self,
        _: &str,
        docs: &[provider::Document],
    ) -> std::result::Result<Vec<(String, f32)>, ()> {
        if self.embedding {
            return Ok(docs.iter().map(|d| (d.id.clone(), 12.0)).collect());
        }
        self.pending().await;
        unreachable!()
    }
}

#[tokio::test]
async fn mem133_provider_deadlines_degrade_and_drop_pending_work() {
    for embedding in [true, false] {
        let mut f = fixture().await;
        races::provider(&mut f, false, false).await;
        let mut second = version(f.record.clone());
        second.record.id = "mem_second".into();
        second.record.lineage_id = Uuid::new_v4();
        second.sources[0].id = "source-second".into();
        import(&f, vec![second]).await.unwrap();
        let p = Arc::new(PendingProvider {
            embedding,
            entered: Default::default(),
            cancelled: AtomicUsize::new(0),
        });
        f.retrieval.provider = Some(p.clone());
        let _clock = timing::test_clock::pause().await;
        let (reply, ()) = tokio::join!(
            f.retrieval.recall(&f.scope, &f.fence, query(), true),
            async {
                p.entered.notified().await;
                tokio::time::advance(Duration::from_millis(STAGE_MS + 1)).await;
            }
        );
        tokio::time::resume();
        let reply = reply.unwrap();
        assert_eq!(reply["degraded"], true);
        assert_eq!(reply["degradation"]["reason"], "latency_budget_exceeded");
        assert_eq!(
            reply["degradation"]["stage"],
            if embedding { "embedding" } else { "rerank" }
        );
        assert_eq!(reply["semantic_available"], !embedding);
        assert_eq!(p.cancelled.load(Ordering::SeqCst), 1);
        let outcome: String = sqlx::query_scalar(
            "SELECT outcome FROM memory_recall_observations WHERE binding_id=$1",
        )
        .bind(f.scope.binding_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        assert_eq!(outcome, "degraded");
    }
}

#[tokio::test]
async fn mem133_outer_deadline_and_caller_cancellation_publish_no_receipt() {
    for (cancel, at) in [
        (false, Stage::CandidateSql),
        (true, Stage::CandidateSql),
        (false, Stage::DeliveryGraph),
    ] {
        let mut f = empty_fixture().await;
        if at == Stage::DeliveryGraph {
            f.scope.scope_type = "global_user".into();
            f.scope.repository_id = None;
            f.record.scope_type = "global_user".into();
            f.record.applicability = Applicability::OwnerPreference;
            sqlx::query("UPDATE memory_facade_bindings SET scope_type='global_user',repository_id=NULL WHERE id=$1")
                .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
        }
        import(&f, vec![version(f.record.clone())]).await.unwrap();
        let entered = Arc::new(tokio::sync::Notify::new());
        let dropped = Arc::new(AtomicUsize::new(0));
        let (signal, count) = (entered.clone(), dropped.clone());
        let hook = Arc::new(move |stage| {
            let (signal, count) = (signal.clone(), count.clone());
            Box::pin(async move {
                if stage == at {
                    let _dropped = Dropped(&count);
                    signal.notify_one();
                    std::future::pending::<()>().await;
                }
            }) as std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
        });
        let _clock = timing::test_clock::pause().await;
        {
            let call =
                TEST_STAGE.scope(hook, f.retrieval.recall(&f.scope, &f.fence, query(), false));
            tokio::pin!(call);
            if cancel {
                tokio::select! {
                    _ = &mut call => panic!("pending stage completed"),
                    _ = entered.notified() => {}
                }
            } else {
                let (result, ()) = tokio::join!(&mut call, async {
                    entered.notified().await;
                    tokio::time::advance(Duration::from_millis(ASKED_MS + 1)).await;
                });
                assert_eq!(result.unwrap_err(), Error::Timeout);
            }
        }
        tokio::time::resume();
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
        let receipts: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM memory_retrieval_receipts WHERE binding_id=$1",
        )
        .bind(f.scope.binding_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        assert_eq!(receipts, 0);
        let (outcome, class): (Option<String>, Option<String>) = sqlx::query_as(
            "SELECT outcome,failure_class FROM memory_recall_observations WHERE binding_id=$1",
        )
        .bind(f.scope.binding_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        assert_eq!(
            outcome.as_deref(),
            if cancel { None } else { Some("failed") }
        );
        assert_eq!(
            class.as_deref(),
            if cancel { None } else { Some("timeout") }
        );
    }
}

#[tokio::test]
async fn mem133_exhausted_rerank_allocation_degrades_without_a_provider_timeout() {
    let mut f = fixture().await;
    races::provider(&mut f, false, false).await;
    let mut second = version(f.record.clone());
    second.record.id = "mem_second".into();
    second.record.lineage_id = Uuid::new_v4();
    second.sources[0].id = "source-second".into();
    import(&f, vec![second]).await.unwrap();
    let hook = Arc::new(move |stage| {
        Box::pin(async move {
            if stage == Stage::Rerank {
                tokio::time::advance(Duration::from_millis(TASK_START_MS - DELIVERY_MS)).await;
            }
        }) as std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
    });
    let _clock = timing::test_clock::pause().await;
    let reply = TEST_STAGE
        .scope(hook, f.retrieval.recall(&f.scope, &f.fence, query(), true))
        .await
        .unwrap();
    tokio::time::resume();
    assert_eq!(reply["degraded"], true);
    assert_eq!(reply["degradation"]["stage"], "rerank");
    assert_eq!(reply["degradation"]["reason"], "latency_budget_exceeded");
    let t: Value =
        sqlx::query_scalar("SELECT timing FROM memory_recall_observations WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(t["stage_timeouts"], json!({}));
    assert_eq!(t["deadline_exhausted"], false);
}
