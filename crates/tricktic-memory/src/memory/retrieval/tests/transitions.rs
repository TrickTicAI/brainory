use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use timing::{Stage, TEST_STAGE};

#[tokio::test]
async fn mem111_transition_categories_preserve_retry_and_fences() {
    let mut evidence = Vec::new();
    for change in [
        "corpus",
        "model",
        "cache",
        "policy",
        "revocation",
        "expiry",
        "permission",
        "erasure",
        "combined",
        "repeated_model",
    ] {
        let f = fixture().await;
        let pool = f.pool.clone();
        let binding = f.scope.binding_id;
        let _clock = timing::test_clock::pause().await;
        // Cache expiry is a miss, never a configuration conflict.
        if change == "cache" {
            f.retrieval
                .recall(&f.scope, &f.fence, query(), false)
                .await
                .unwrap();
        }
        let baseline: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM memory_retrieval_receipts WHERE binding_id=$1",
        )
        .bind(binding)
        .fetch_one(&pool)
        .await
        .unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hook = Arc::new(move |stage| {
            let pool = pool.clone();
            let hits = hits.clone();
            Box::pin(async move {
                let at = match change {
                    "cache" => Stage::SelectionCache,
                    "model" | "repeated_model" | "revocation" | "expiry" => Stage::Readmission,
                    _ => Stage::CandidateReadmission,
                };
                if stage != at {
                    return;
                }
                if hits.fetch_add(1, Ordering::SeqCst) > 0 && change != "repeated_model" {
                    return;
                }
                match change {
                    "corpus" => {
                        sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1").bind(binding).execute(&pool).await.unwrap();
                    }
                    "model" | "repeated_model" => {
                        sqlx::query("INSERT INTO memory_retrieval_config(binding_id,revision) VALUES($1,1) ON CONFLICT(binding_id) DO UPDATE SET revision=memory_retrieval_config.revision+1").bind(binding).execute(&pool).await.unwrap();
                    }
                    "cache" => {
                        sqlx::query("UPDATE memory_retrieval_cache SET expires_at=clock_timestamp()-interval '1 second' WHERE binding_id=$1").bind(binding).execute(&pool).await.unwrap();
                    }
                    "policy" => {
                        sqlx::query("UPDATE memory_item_store_state SET mode='off',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1").bind(binding).execute(&pool).await.unwrap();
                    }
                    "revocation" => {
                        sqlx::query("UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE binding_id=$1").bind(binding).execute(&pool).await.unwrap();
                    }
                    "expiry" => {
                        sqlx::query("UPDATE memory_facade_grants SET expires_at=clock_timestamp()-interval '1 second' WHERE binding_id=$1").bind(binding).execute(&pool).await.unwrap();
                    }
                    "permission" => {
                        sqlx::query("UPDATE memory_item_store_state SET permission_revision=permission_revision+1 WHERE binding_id=$1").bind(binding).execute(&pool).await.unwrap();
                    }
                    "erasure" => {
                        sqlx::query("UPDATE memory_item_store_state SET deletion_watermark=deletion_watermark+1 WHERE binding_id=$1").bind(binding).execute(&pool).await.unwrap();
                    }
                    "combined" => {
                        sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1,permission_revision=permission_revision+1,deletion_watermark=deletion_watermark+1,policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1").bind(binding).execute(&pool).await.unwrap();
                    }
                    _ => unreachable!(),
                }
            }) as std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
        });
        let result = TEST_STAGE
            .scope(hook, f.retrieval.recall(&f.scope, &f.fence, query(), false))
            .await;
        tokio::time::resume();
        let denied = matches!(
            change,
            "policy"
                | "permission"
                | "erasure"
                | "combined"
                | "repeated_model"
                | "revocation"
                | "expiry"
        );
        if denied {
            assert_eq!(
                result.unwrap_err(),
                if matches!(change, "revocation" | "expiry") {
                    Error::NotFound
                } else {
                    Error::Conflict
                },
                "{change}"
            );
        } else {
            assert!(
                !result.unwrap()["items"].as_array().unwrap().is_empty(),
                "{change}"
            );
        }
        let timing: Value = sqlx::query_scalar("SELECT timing FROM memory_recall_observations WHERE binding_id=$1 ORDER BY created_at DESC LIMIT 1")
            .bind(binding).fetch_one(&f.pool).await.unwrap();
        // EX-295: a moved number alone ("corpus") is recorded, not repeated.
        let attempts = if matches!(change, "model" | "repeated_model") {
            2
        } else {
            1
        };
        assert_eq!(timing["attempts"], attempts, "{change}: {timing}");
        let category = if change == "repeated_model" {
            "model"
        } else if change == "revocation" {
            "grant"
        } else {
            change
        };
        if change == "combined" {
            for name in ["policy", "permission", "erasure"] {
                assert_eq!(timing["detail"]["changes"][name], 1);
            }
        } else if change != "cache" {
            assert!(timing["detail"]["changes"][category].as_u64().unwrap() >= 1);
        } else {
            assert_eq!(
                timing["detail"]["cache_hit_miss"]["selection"],
                json!([0, 1])
            );
        }
        let receipts: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM memory_retrieval_receipts WHERE binding_id=$1",
        )
        .bind(binding)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        assert_eq!(receipts - baseline, i64::from(!denied), "{change}");
        evidence.push(json!({"change":change,"attempts":attempts,"denied":denied,"timing":timing}));
        eprintln!(
            "MEM111_TRANSITION {}",
            json!({"change":change,"attempts":attempts,"denied":denied,"timing":timing})
        );
    }
    latency::write_evidence("transitions.json", &json!(evidence));
}
