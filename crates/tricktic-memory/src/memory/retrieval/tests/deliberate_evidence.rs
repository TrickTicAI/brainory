//! EX-175: per-candidate evidence for asked recall, under the owner's switches.
use super::*;
use diagnostics::{Budget, Window, TEST_WINDOW};

async fn learning() -> Fixture {
    let mut f = fixture().await;
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs = vec![2, 1, 1];
    f
}
fn window(f: &Fixture, budget: Budget) -> Window {
    let now = OffsetDateTime::now_utc().unix_timestamp();
    Window {
        start: now - 1,
        end: now + 3600,
        bindings: vec![f.scope.binding_id],
        budget,
    }
}
async fn receipt(f: &Fixture, reply: &Value, path: &str) -> Option<Value> {
    sqlx::query_scalar(&format!(
        "SELECT snapshot#>'{{{path}}}' FROM memory_retrieval_receipts WHERE id=$1"
    ))
    .bind(serde_json::from_value::<Uuid>(reply["recall_id"].clone()).unwrap())
    .fetch_one(&f.pool)
    .await
    .unwrap()
}
async fn uncached(f: &Fixture) {
    sqlx::query("DELETE FROM memory_retrieval_cache WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn mem175_asked_lookup_records_candidates_only_in_an_eligible_window() {
    let f = learning().await;
    let plain = f
        .retrieval
        .recall(&f.scope, &f.fence, query(), false)
        .await
        .unwrap();
    assert!(receipt(&f, &plain, "deliberate_evidence").await.is_none());
    let other = Window {
        bindings: vec![Uuid::new_v4()],
        ..window(&f, Budget::Eligible)
    };
    // A legacy-budget window or one naming another binding records nothing.
    for config in [window(&f, Budget::Legacy), other] {
        uncached(&f).await;
        TEST_WINDOW
            .scope(Some(config), async {
                let reply = f
                    .retrieval
                    .recall(&f.scope, &f.fence, query(), false)
                    .await
                    .unwrap();
                assert_eq!(reply["memory_item_ids"], plain["memory_item_ids"]);
                assert!(receipt(&f, &reply, "deliberate_evidence").await.is_none());
                let marker: Option<String> = sqlx::query_scalar(
                    "SELECT diagnostic_admission FROM memory_retrieval_receipts WHERE id=$1",
                )
                .bind(serde_json::from_value::<Uuid>(reply["recall_id"].clone()).unwrap())
                .fetch_one(&f.pool)
                .await
                .unwrap();
                assert!(
                    marker.is_none(),
                    "an asked lookup without evidence takes no slot"
                );
            })
            .await;
    }
    uncached(&f).await;
    TEST_WINDOW
        .scope(Some(window(&f, Budget::Eligible)), async {
            let reply = f.retrieval.recall(&f.scope, &f.fence, query(), false).await.unwrap();
            // Evidence never changes what is returned.
            assert_eq!(reply["memory_item_ids"], plain["memory_item_ids"]);
            let e = receipt(&f, &reply, "deliberate_evidence").await.unwrap();
            assert_eq!(e["version"], "memory.deliberate-candidates/v1");
            assert_eq!(e["reranker"], "absent");
            assert_eq!(e["collection"]["slot"], 1);
            let rows = e["candidates"]["rows"].as_array().unwrap();
            assert!(rows.iter().any(|r| r["relevance_and_supersession_passed"] == true));
            assert!(rows.iter().all(|r| r["fusion_rank"].is_u64() && r["item_sha256"].is_string()));
            let text = e.to_string();
            assert!(!text.contains(&query().query) && !text.contains("mem_"), "content-free");
            assert!(receipt(&f, &reply, "automatic_gate").await.is_none());
            // Task starts and asked lookups share the window's reserved slots.
            let hook = f.retrieval.recall(&f.scope, &f.fence, query(), true).await.unwrap();
            let gate = receipt(&f, &hook, "automatic_gate,causal_evidence").await.unwrap();
            assert_eq!(gate["collection"]["slot"], 2);
            for _ in 2..12 {
                uncached(&f).await;
                f.retrieval.recall(&f.scope, &f.fence, query(), false).await.unwrap();
            }
            uncached(&f).await;
            let last = f.retrieval.recall(&f.scope, &f.fence, query(), false).await.unwrap();
            assert_eq!(last["memory_item_ids"], plain["memory_item_ids"]);
            assert!(receipt(&f, &last, "deliberate_evidence").await.is_none());
            let reserved: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_receipts WHERE binding_id=$1 AND diagnostic_admission='reserved'")
                .bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
            assert_eq!(reserved, 12);
        })
        .await;
}
