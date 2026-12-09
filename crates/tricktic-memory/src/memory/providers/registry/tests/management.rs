use super::*;
#[tokio::test]
async fn all_eight_surfaces_use_their_typed_adapter_and_preserve_assignment_history() {
    let f = Fixture::new().await;
    f.policies(true).await;
    for s in Surface::ALL {
        let mut assignment = f.assignment();
        if let Assignment::Model { selection: m } = &mut assignment {
            m.capability = capability(s);
            if matches!(
                s,
                Surface::UsefulnessJudge
                    | Surface::DistillQualityJudge
                    | Surface::PromotionAuditJudge
            ) {
                m.model = "fixture-judge".into();
            }
            if s != Surface::Embedding {
                m.space = None;
            }
        }
        let path = format!("/settings/model-surfaces/{}/assignment", s.key());
        let result = f
            .ok(
                "PATCH",
                &path,
                0,
                json!({"action":"draft","assignment":assignment}),
            )
            .await;
        let revision = result["revision"].as_i64().unwrap();
        let result = f
            .ok(
                "POST",
                &format!("/settings/model-surfaces/{}/test", s.key()),
                revision,
                Value::Null,
            )
            .await;
        assert_eq!(result["verified"], true, "{}", s.key());
        f.ok("PATCH", &path, revision, json!({"action":"apply"}))
            .await;
    }
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 12);
    let history = f
        .service
        .export_configuration_page(&f.scope, &f.fence, "history", None)
        .await
        .unwrap();
    assert_eq!(history["items"].as_array().unwrap().len(), 8);
    for collection in ["assignments", "policies", "credentials"] {
        let exported = f
            .service
            .export_configuration_page(&f.scope, &f.fence, collection, None)
            .await
            .unwrap();
        assert_eq!(exported["collection"], collection);
    }
}
#[tokio::test]
async fn eight_surfaces_deterministic_and_optional_readiness() {
    let f = Fixture::new().await;
    let v = f
        .ok("GET", "/settings/model-surfaces", 0, Value::Null)
        .await;
    assert_eq!(v["surfaces"].as_array().unwrap().len(), 8);
    assert_eq!(v["surfaces"][0]["state"], "deterministic");
    assert_eq!(v["surfaces"][2]["required"], false);
    assert_eq!(v["diagnostic_body_capture"], false);
}
#[tokio::test]
async fn draft_test_apply_preserves_active_until_verified() {
    let f = Fixture::new().await;
    f.policies(true).await;
    let rev = f.draft(f.assignment()).await;
    assert_eq!(
        f.call(
            "PATCH",
            "/settings/model-surfaces/memory.embedding/assignment",
            rev,
            json!({"action":"apply"})
        )
        .await
        .status,
        409
    );
    assert_eq!(f.test(rev).await["verified"], true);
    f.ok(
        "PATCH",
        "/settings/model-surfaces/memory.embedding/assignment",
        rev,
        json!({"action":"apply"}),
    )
    .await;
    let view = f
        .ok("GET", "/settings/model-surfaces", 0, Value::Null)
        .await;
    assert_eq!(view["surfaces"][0]["state"], "ready");
    assert!(view["surfaces"][0]["draft"].is_null());
    let usage = f.ok("GET", "/settings/memory-usage", 0, Value::Null).await;
    assert_eq!(usage["items"][0]["cost"]["source"], "observed");
    assert_eq!(usage["items"][0]["purpose"], "setup");
    assert!(!usage.to_string().contains("Synthetic memory"));
}
#[tokio::test]
async fn changed_policy_invalidates_verification_receipt() {
    let f = Fixture::new().await;
    f.policies(true).await;
    let rev = f.draft(f.assignment()).await;
    assert_eq!(f.test(rev).await["verified"], true);
    f.ok(
        "PUT",
        "/settings/memory-budget",
        1,
        json!({"scope":"project","policy":policy()}),
    )
    .await;
    assert_eq!(
        f.call(
            "PATCH",
            "/settings/model-surfaces/memory.embedding/assignment",
            rev,
            json!({"action":"apply"})
        )
        .await
        .status,
        409
    );
}
#[tokio::test]
async fn stale_secret_assignment_and_unknown_catalog_never_egress() {
    let f = Fixture::new().await;
    f.policies(true).await;
    let mut unknown = f.assignment();
    if let Assignment::Model { selection: m } = &mut unknown {
        m.model_revision = "missing".into();
    }
    assert_eq!(
        f.call(
            "PATCH",
            "/settings/model-surfaces/memory.embedding/assignment",
            0,
            json!({"action":"draft","assignment":unknown})
        )
        .await
        .status,
        503
    );
    let rev = f.draft(f.assignment()).await;
    assert_eq!(
        f.call(
            "POST",
            "/settings/model-surfaces/memory.embedding/test",
            rev + 1,
            Value::Null
        )
        .await
        .status,
        409
    );
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 0);
}
#[tokio::test]
async fn authenticated_owner_current_fence_and_capabilities_required() {
    let f = Fixture::new().await;
    let mut request = f.request("GET", "/settings/model-surfaces", 0, Value::Null);
    request.scope.actor_id = Uuid::new_v4();
    assert_eq!(f.service.dispatch(request).await.status, 404);
    let mut request = f.request("GET", "/settings/model-surfaces", 0, Value::Null);
    request.fence.deletion_watermark += 1;
    assert_eq!(f.service.dispatch(request).await.status, 409);
    sqlx::query(
        "UPDATE memory_facade_grants SET expires_at=now()-interval '1 second' WHERE binding_id=$1",
    )
    .bind(f.scope.binding_id)
    .execute(&f.pool)
    .await
    .unwrap();
    assert_eq!(
        f.call("GET", "/settings/model-surfaces", 0, Value::Null)
            .await
            .status,
        404
    );
}
