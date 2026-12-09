use super::*;

#[tokio::test]
async fn changed_credential_pin_is_enabled_but_inapplicable_without_leaking_values() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let p = Pair::new().await;
    p.enable().await;
    sqlx::query("UPDATE memory_generation_backups SET primary_model=jsonb_set(primary_model,'{credential}',jsonb_build_object('id','11111111-1111-4111-8111-111111111111','revision',1))")
        .execute(&p.f.pool).await.unwrap();
    let status = p.settings("GET", 0, Value::Null).await;
    assert_eq!(status.status, 200);
    let config = &status.body["configurations"][0];
    assert_eq!(config["enabled"], true);
    assert_eq!(config["applicable"], false);
    assert_eq!(config["reason"], "primary_credential_changed");
    assert!(!status
        .body
        .to_string()
        .contains("11111111-1111-4111-8111-111111111111"));
    p.claude.behavior.store(1, Ordering::SeqCst);
    assert_eq!(p.f.run(Mode::PromotionAudit).await.state, "queued");
    p.due().await;
    assert!(!p.f.worker().run_one().await.unwrap());
    assert_eq!(p.claude.calls.load(Ordering::SeqCst), 1);
    assert_eq!(p.codex.calls.load(Ordering::SeqCst), 0);
    assert_eq!(p.f.committed().await, 0);
}

#[tokio::test]
async fn matching_backup_quota_and_invalid_schema_never_commit_or_loop() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    for behavior in [1, 5] {
        let p = Pair::new().await;
        p.enable().await;
        p.claude.behavior.store(1, Ordering::SeqCst);
        p.codex.behavior.store(behavior, Ordering::SeqCst);
        assert_eq!(p.f.run(Mode::PromotionAudit).await.state, "queued");
        p.due().await;
        assert!(p.f.worker().run_one().await.unwrap());
        assert_eq!(p.claude.calls.load(Ordering::SeqCst), 1);
        assert_eq!(p.codex.calls.load(Ordering::SeqCst), 1);
        assert_eq!(p.f.committed().await, 0);
        assert!(!p.f.worker().run_one().await.unwrap());
        let usage:Vec<(String,i64)>=sqlx::query_as("SELECT assignment->>'provider',count(*) FROM memory_provider_usage WHERE purpose='learning' GROUP BY 1 ORDER BY 1")
            .fetch_all(&p.f.pool).await.unwrap();
        assert_eq!(
            usage,
            vec![(p.claude.name.into(), 1), (p.codex.name.into(), 1)]
        );
    }
}

#[tokio::test]
async fn changing_primary_invalidates_test_until_explicit_retest_and_rebind() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let p = Pair::new().await;
    let mut r = p.f.dispatch("GET", "", 0, Value::Null);
    r.path = format!("{}/roles/judge", memory_protocol::memory::settings::PREFIX);
    let role = p.f.service.dispatch(r).await;
    let choice = role.body["choices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["provider"] == p.codex.name)
        .unwrap()["id"]
        .clone();
    for s in Role::Judge.surfaces() {
        let revision: i64 = sqlx::query_scalar(
            "SELECT revision FROM memory_provider_assignments WHERE binding_id=$1 AND surface=$2",
        )
        .bind(p.f.scope.binding_id)
        .bind(s.key())
        .fetch_one(&p.f.pool)
        .await
        .unwrap();
        let draft=p.f.ok("PATCH",&format!("/settings/model-surfaces/{}/assignment",s.key()),revision,
            json!({"action":"draft","assignment":{"state":"model","selection":p.codex.model()}})).await;
        p.f.ok(
            "POST",
            &format!("/settings/model-surfaces/{}/test", s.key()),
            draft["revision"].as_i64().unwrap(),
            Value::Null,
        )
        .await;
    }
    // Only the exact primary changes, keeping draft, freshness and policy fixed.
    sqlx::query("UPDATE memory_provider_assignments SET active=jsonb_set(active,'{selection,credential}',jsonb_build_object('id','11111111-1111-4111-8111-111111111111','revision',1)) WHERE binding_id=$1 AND surface=ANY($2)")
        .bind(p.f.scope.binding_id).bind(Role::Judge.surfaces().iter().map(|s|s.key()).collect::<Vec<_>>())
        .execute(&p.f.pool).await.unwrap();
    let denied = p
        .settings("PUT", 0, json!({"enabled":true,"choice":choice}))
        .await;
    assert_ne!(denied.status, 200);
    for s in Role::Judge.surfaces() {
        let revision: i64 = sqlx::query_scalar(
            "SELECT revision FROM memory_provider_assignments WHERE binding_id=$1 AND surface=$2",
        )
        .bind(p.f.scope.binding_id)
        .bind(s.key())
        .fetch_one(&p.f.pool)
        .await
        .unwrap();
        p.f.ok(
            "POST",
            &format!("/settings/model-surfaces/{}/test", s.key()),
            revision,
            Value::Null,
        )
        .await;
    }
    let rebound = p
        .settings("PUT", 0, json!({"enabled":true,"choice":choice}))
        .await;
    assert_eq!(rebound.status, 200, "{}", rebound.body);
    assert!(rebound.body["configurations"]
        .as_array()
        .unwrap()
        .iter()
        .all(|c| c["applicable"] == true));
    let unchanged:bool=sqlx::query_scalar("SELECT bool_and(active#>>'{selection,provider}'=$2) FROM memory_provider_assignments WHERE binding_id=$1 AND surface=ANY($3)")
        .bind(p.f.scope.binding_id).bind(p.claude.name).bind(Role::Judge.surfaces().iter().map(|s|s.key()).collect::<Vec<_>>())
        .fetch_one(&p.f.pool).await.unwrap();
    assert!(unchanged);
}
