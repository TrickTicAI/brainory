use super::*;
#[tokio::test]
async fn rejected_model_substitution_keeps_observed_cost_without_caching_content() {
    let f = Fixture::new().await;
    f.policies(true).await;
    let rev = f.draft(f.assignment()).await;
    f.fake.behavior.store(8, Ordering::SeqCst);
    assert_eq!(f.test(rev).await["verified"], false);
    let usage = f.ok("GET", "/settings/memory-usage", 0, Value::Null).await;
    assert_eq!(
        usage["items"][0]["cost"],
        json!({"source":"observed","microusd":7})
    );
    assert!(!usage.to_string().contains("unapproved-provider-response"));
    let dirty: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_provider_usage WHERE response IS NOT NULL")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(dirty, 0);
}
#[tokio::test]
async fn estimated_cost_is_distinct_and_a_stored_dollar_ceiling_refuses_nothing() {
    let f = Fixture::new().await;
    f.policies(true).await;
    let mut p = policy();
    // A ceiling written before ADR 0005, smaller than two calls' old bound.
    p.limits.spend_microusd_per_hour = 25;
    f.ok(
        "PUT",
        "/settings/memory-budget",
        1,
        json!({"scope":"tenant","policy":p}),
    )
    .await;
    let rev = f.draft(f.assignment()).await;
    f.fake.behavior.store(7, Ordering::SeqCst);
    assert_eq!(f.test(rev).await["verified"], true);
    let usage = f.ok("GET", "/settings/memory-usage", 0, Value::Null).await;
    assert_eq!(usage["items"][0]["cost"]["source"], "estimated");
    assert_eq!(f.test(rev).await["verified"], true);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 2);
}
#[tokio::test]
async fn no_call_reserves_money_or_meets_a_dollar_ceiling_and_request_limits_still_apply() {
    let f = Fixture::new().await;
    f.policies(true).await;
    let mut p = policy();
    // A stored hourly dollar ceiling of zero once refused every metered call.
    p.limits.spend_microusd_per_hour = 0;
    p.limits.requests_per_hour = 7;
    f.ok(
        "PUT",
        "/settings/memory-budget",
        1,
        json!({"scope":"tenant","policy":p}),
    )
    .await;
    // The policy still loads and is returned with the ceiling it holds.
    let stored = f.ok("GET", "/settings/memory-budget", 0, Value::Null).await;
    assert!(stored["policies"].as_array().unwrap().iter().any(|p| {
        p["scope"] == "tenant" && p["policy"]["limits"]["spend_microusd_per_hour"] == 0
    }));
    let rev = f.draft(f.assignment()).await;
    // Metered calls, with an observed and with an estimated cost.
    assert_eq!(f.test(rev).await["verified"], true);
    f.fake.behavior.store(7, Ordering::SeqCst);
    assert_eq!(f.test(rev).await["verified"], true);
    assert_eq!(f.test(rev).await["verified"], true);
    let reserved: Vec<i64> =
        sqlx::query_scalar("SELECT reserved_microusd FROM memory_provider_usage")
            .fetch_all(&f.pool)
            .await
            .unwrap();
    assert_eq!(reserved, [0, 0, 0]);
    // Request limits still apply: 3 calls x 2 attempts used, 2 more exceed 7.
    assert_eq!(f.test(rev).await["state"], "quota");
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 3);
    // Any stored value loads, the highest one included.
    let mut p = policy();
    p.limits.spend_microusd_per_hour = u64::MAX;
    f.ok(
        "PUT",
        "/settings/memory-budget",
        2,
        json!({"scope":"tenant","policy":p}),
    )
    .await;
    assert_eq!(f.test(rev).await["verified"], true);
}
#[tokio::test]
async fn policy_deny_before_any_paid_egress_and_body_capture_refused() {
    let f = Fixture::new().await;
    let rev = f.draft(f.assignment()).await;
    assert_eq!(f.test(rev).await["state"], "policy");
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 0);
    let mut p = policy();
    p.diagnostic_body_capture = true;
    assert_eq!(
        f.call(
            "PUT",
            "/settings/memory-budget",
            0,
            json!({"scope":"tenant","policy":p})
        )
        .await
        .status,
        400
    );
    f.policies(true).await;
    let mut p = policy();
    p.cloud_allowed = false;
    f.ok(
        "PUT",
        "/settings/memory-budget",
        1,
        json!({"scope":"tenant","policy":p}),
    )
    .await;
    assert_eq!(f.test(rev).await["state"], "policy");
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 0);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_provider_usage")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}
#[tokio::test]
async fn setup_auth_quota_unavailable_recovery_keeps_draft() {
    let f = Fixture::new().await;
    f.policies(true).await;
    let rev = f.draft(f.assignment()).await;
    for (behavior, state) in [(1, "credentials"), (2, "quota"), (6, "unavailable")] {
        f.fake.behavior.store(behavior, Ordering::SeqCst);
        assert_eq!(f.test(rev).await["state"], state);
        let v = f
            .ok("GET", "/settings/model-surfaces", 0, Value::Null)
            .await;
        assert_eq!(v["surfaces"][0]["active"]["state"], "deterministic");
        assert!(!v["surfaces"][0]["draft"].is_null());
    }
    f.fake.behavior.store(0, Ordering::SeqCst);
    assert_eq!(f.test(rev).await["verified"], true);
}
#[tokio::test]
async fn setup_short_deadline_keeps_unknown_cost_and_does_not_apply_draft() {
    let f = Fixture::new().await;
    let mut p = policy();
    // The call never answers, so only the deadline ends it. The owner's limit
    // is just below the four seconds a setup call gets at most: it must win,
    // and it still leaves a busy host time to send the call first.
    p.limits.timeout_ms = 3_900;
    for scope in ["tenant", "project"] {
        f.ok(
            "PUT",
            "/settings/memory-budget",
            0,
            json!({"scope":scope,"policy":p}),
        )
        .await;
    }
    let revision = f.draft(f.assignment()).await;
    f.fake.behavior.store(9, Ordering::SeqCst);
    let result = f.test(revision).await;
    assert_eq!(result["state"], "timeout");
    assert_eq!(result["verified"], false);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 1);
    let usage = f.ok("GET", "/settings/memory-usage", 0, Value::Null).await;
    assert_eq!(usage["items"][0]["cost"]["source"], "unknown");
    let failure: Value =
        sqlx::query_scalar("SELECT failure FROM memory_provider_usage WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(failure, json!({"class":"timeout","limit_ms":3_900}));
    let settings = f
        .ok("GET", "/settings/model-surfaces", 0, Value::Null)
        .await;
    assert_eq!(settings["surfaces"][0]["active"]["state"], "deterministic");
    assert!(!settings["surfaces"][0]["draft"].is_null());
}
#[tokio::test]
async fn reservation_expiry_is_timeout_but_explicit_cancellation_stays_cancelled() {
    for (state, expired, expected) in [
        ("dispatched", true, "timeout"),
        ("cancelled", false, "unavailable"),
        ("cancelled", true, "unavailable"),
    ] {
        let f = Fixture::new().await;
        f.policies(true).await;
        let revision = f.draft(f.assignment()).await;
        // Hold the fake response until the durable reservation is changed.
        // This forces the database deadline path without scheduler timing.
        f.fake.behavior.store(9, Ordering::SeqCst);
        let (result, ()) = tokio::join!(f.test(revision), async {
            f.fake.started.notified().await;
            let changed = sqlx::query("UPDATE memory_provider_usage SET state=$1,expires_at=CASE WHEN $2 THEN clock_timestamp()-interval '1 second' ELSE expires_at END WHERE binding_id=$3 AND state='dispatched'")
                .bind(state).bind(expired).bind(f.scope.binding_id)
                .execute(&f.pool).await.unwrap();
            assert_eq!(changed.rows_affected(), 1);
        });
        assert_eq!(result["state"], expected, "{state}, expired={expired}");
        assert_eq!(result["verified"], false);
        assert_eq!(f.fake.calls.load(Ordering::SeqCst), 1);
        let (recorded, cost, response): (String, Value, Option<Value>) = sqlx::query_as(
            "SELECT state,cost,response FROM memory_provider_usage WHERE binding_id=$1",
        )
        .bind(f.scope.binding_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        assert_eq!(
            recorded,
            if state == "dispatched" {
                "failed"
            } else {
                "cancelled"
            }
        );
        assert_eq!(cost, json!({"source":"unknown"}));
        assert!(response.is_none());
    }
}
#[tokio::test]
async fn confirmed_unsent_retry_is_bounded_but_uncertain_calls_are_not_retried() {
    let f = Fixture::new().await;
    // This checks retry semantics, not a 200ms scheduler deadline. Keep the
    // short deadline in the dedicated timeout tests; allow live DB checks and
    // retry backoff to finish under parallel runner contention here.
    let mut p = policy();
    p.limits.timeout_ms = 2_000;
    for scope in ["tenant", "project"] {
        f.ok(
            "PUT",
            "/settings/memory-budget",
            0,
            json!({"scope":scope,"policy":p}),
        )
        .await;
    }
    let rev = f.draft(f.assignment()).await;
    f.fake.behavior.store(5, Ordering::SeqCst);
    assert_eq!(f.test(rev).await["verified"], true);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 2);
    f.fake.behavior.store(4, Ordering::SeqCst);
    assert_eq!(f.test(rev).await["verified"], false);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 3);
    let usage = f.ok("GET", "/settings/memory-usage", 0, Value::Null).await;
    assert!(usage["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["cost"]["source"] == "unknown" && v["attempts"] == 1));
}
#[tokio::test]
async fn simultaneous_tenant_budget_admission_is_atomic_across_projects() {
    let f = Fixture::new().await;
    f.policies(true).await;
    let g = Fixture::seed(f.pool.clone(), f.fake.clone(), Some(f.scope.tenant_id)).await;
    g.policies(false).await;
    let mut p = policy();
    p.limits.concurrency = 1;
    // Keep the first request admitted until the other project is rejected.
    // A 200ms sleep raced the runner scheduler and tested expiry, not atomicity.
    p.limits.timeout_ms = 4000;
    for (fixture, scope) in [(&f, "tenant"), (&f, "project"), (&g, "project")] {
        fixture
            .ok(
                "PUT",
                "/settings/memory-budget",
                1,
                json!({"scope":scope,"policy":p}),
            )
            .await;
    }
    let a = f.draft(f.assignment()).await;
    let b = g.draft(g.assignment()).await;
    f.fake.behavior.store(9, Ordering::SeqCst);
    let (one, two) = tokio::join!(f.test(a), async {
        f.fake.started.notified().await;
        let rejected = g.test(b).await;
        f.fake.release.notify_one();
        rejected
    });
    assert_eq!(one["verified"], true);
    assert_eq!(two["state"], "quota");
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 1);
}
#[tokio::test]
async fn an_uncertain_call_holds_no_money_back_from_the_next_one() {
    let f = Fixture::new().await;
    f.policies(true).await;
    let mut p = policy();
    p.limits.spend_microusd_per_hour = 20;
    f.ok(
        "PUT",
        "/settings/memory-budget",
        1,
        json!({"scope":"tenant","policy":p}),
    )
    .await;
    let rev = f.draft(f.assignment()).await;
    f.fake.behavior.store(4, Ordering::SeqCst);
    assert_eq!(f.test(rev).await["verified"], false);
    f.fake.behavior.store(0, Ordering::SeqCst);
    assert_eq!(f.test(rev).await["verified"], true);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 2);
}
#[tokio::test]
async fn local_assignment_does_not_silently_become_cloud() {
    let f = Fixture::new().await;
    let mut assignment = f.assignment();
    if let Assignment::Model { selection: m } = &mut assignment {
        m.placement = Placement::SelfHosted;
        m.endpoint = "http://127.0.0.1:12345/model".into();
    }
    let rev = f.draft(assignment).await;
    let mut p = policy();
    p.cloud_allowed = false;
    p.endpoints = vec!["http://127.0.0.1:12345/model".into()];
    for scope in ["tenant", "project"] {
        f.ok(
            "PUT",
            "/settings/memory-budget",
            0,
            json!({"scope":scope,"policy":p}),
        )
        .await;
    }
    assert_eq!(f.test(rev).await["verified"], true);
}
#[tokio::test]
async fn grant_expiry_cancels_inflight_setup_and_does_not_publish_response() {
    let f = Fixture::new().await;
    f.policies(true).await;
    let rev = f.draft(f.assignment()).await;
    f.fake.behavior.store(3, Ordering::SeqCst);
    sqlx::query("UPDATE memory_facade_grants SET expires_at=clock_timestamp()+interval '100 milliseconds' WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    let result = f
        .call(
            "POST",
            "/settings/model-surfaces/memory.embedding/test",
            rev,
            Value::Null,
        )
        .await;
    assert_eq!(result.status, 403);
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_provider_usage WHERE response IS NOT NULL")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
}
