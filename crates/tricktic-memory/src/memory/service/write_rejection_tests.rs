//! Disposable host HTTP route: rejected content is not persisted or echoed.
use super::host_tests::{account, host_credential};
use super::project_defaults_tests::post;
use super::*;
use crate::memory::runtime_authority::RuntimeAuthority;

async fn counts(pool: &sqlx::PgPool, binding: Uuid) -> (i64, i64, i64) {
    sqlx::query_as("SELECT (SELECT count(*) FROM memory_write_candidates WHERE binding_id=$1), (SELECT count(*) FROM memory_item_versions WHERE binding_id=$1), (SELECT count(*) FROM memory_write_receipts WHERE binding_id=$1)")
        .bind(binding).fetch_one(pool).await.unwrap()
}

#[tokio::test]
async fn write_rejections_are_actionable_and_atomic_in_both_host_scopes() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let mine = account(&pool).await;
    let a = Authority::with_context(RuntimeAuthority::serving(pool.clone()));
    let (_, token) = host_credential(&pool, mine.tenant, "current").await;
    for (scope, binding) in [
        ("global_user".to_owned(), mine.global),
        (format!("project:{}", mine.project_id), mine.project),
    ] {
        let path = "/api/memory/v1/host/write";
        let content = "The controller installs without a password: `echo FULL_MAIN_SHA | sudo -n /usr/local/sbin/example-install-engine`.";
        let (status, saved) = post(
            &a,
            path,
            &token,
            &scope,
            "benign-save",
            json!({"tool":"remember","arguments":{"content":content,"kind":"semantic"}}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        assert!(saved["remember"]["candidate_id"].is_string());
        let before = counts(&pool, binding).await;
        assert!(before.0 > 0);
        for field in ["content", "title", "summary"] {
            let mut args = json!({"content":"A harmless synthetic fact", "kind":"semantic"});
            args[field] = json!("password=synthetic-fixture");
            let (status, refused) = post(
                &a,
                path,
                &token,
                &scope,
                &format!("secret-{field}"),
                json!({"tool":"remember","arguments":args}),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(refused["code"], "secret_prohibited");
            assert_eq!(refused["retryable"], false);
            assert!(refused["request_id"].is_string());
            let message = refused["message"].as_str().unwrap();
            assert!(message.contains("secret detector"));
            assert!(message.contains("named references"));
            assert!(!refused.to_string().contains("synthetic-fixture"));
            assert_eq!(counts(&pool, binding).await, before);
        }
        // A failed correction must preserve the original pending proposal.
        let (status, refused) = post(&a, path, &token, &scope, "secret-correct",
            json!({"tool":"correct","arguments":{"memory_item_id":saved["remember"]["candidate_id"],"content":"token=synthetic-fixture"}})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
        assert_eq!(refused["code"], "secret_prohibited");
        assert_eq!(counts(&pool, binding).await, before);
        // Even a malformed request containing a credential keeps its actual
        // format error: no post-hoc guess by rescanning the body.
        let (status, invalid) = post(
            &a,
            path,
            &token,
            &scope,
            "invalid-save",
            json!({"tool":"unknown", "arguments":{"content":"password=synthetic-fixture"}}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(invalid["code"], "invalid_request");
        assert!(invalid["message"].as_str().unwrap().contains("tool schema"));
        assert!(!invalid.to_string().contains("synthetic-fixture"));
        assert_eq!(counts(&pool, binding).await, before);
    }
}
