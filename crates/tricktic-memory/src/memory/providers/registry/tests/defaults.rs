//! EX-18: the owner makes one tested assignment the account default; every
//! project of that account follows it, and no other account does.
use super::*;
use crate::memory::{providers::registry::defaults, runtime_authority::RuntimeAuthority};

fn rerank(f: &Fixture) -> Value {
    let mut assignment = f.assignment();
    if let Assignment::Model { selection: m } = &mut assignment {
        m.capability = Capability::Rerank;
        m.space = None;
    }
    serde_json::to_value(assignment).unwrap()
}

async fn apply(f: &Fixture, assignment: Value) {
    let path = "/settings/model-surfaces/memory.rerank/assignment";
    let current = f
        .ok("GET", "/settings/model-surfaces", 0, Value::Null)
        .await["surfaces"][1]["revision"]
        .as_i64()
        .unwrap();
    let revision = f
        .ok(
            "PATCH",
            path,
            current,
            json!({"action":"draft","assignment":assignment}),
        )
        .await["revision"]
        .as_i64()
        .unwrap();
    let tested = f
        .ok(
            "POST",
            "/settings/model-surfaces/memory.rerank/test",
            revision,
            Value::Null,
        )
        .await;
    assert_eq!(tested["verified"], true, "{tested}");
    f.ok("PATCH", path, revision, json!({"action":"apply"}))
        .await;
}

async fn active(f: &Fixture) -> (Value, Option<i64>) {
    sqlx::query_as("SELECT active,default_revision FROM memory_provider_assignments WHERE binding_id=$1 AND surface='memory.rerank'")
        .bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap()
}

#[tokio::test]
async fn promoted_default_is_followed_by_every_project_of_the_account() {
    let f = Fixture::new().await;
    f.policies(true).await;
    // Only the applied, tested assignment is ever promoted, never a draft.
    apply(&f, rerank(&f)).await;

    // Only the owner changes account defaults, at the current revision.
    let mut agent = f.request(
        "POST",
        "/settings/model-defaults/memory.rerank",
        0,
        json!({}),
    );
    agent.scope.actor_kind = ActorKind::Agent;
    assert_ne!(f.service.dispatch(agent).await.status, 200);
    let none: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_account_model_defaults WHERE account_id=$1",
    )
    .bind(f.scope.tenant_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(none, 0);
    assert_eq!(
        f.call(
            "POST",
            "/settings/model-defaults/memory.rerank",
            1,
            json!({})
        )
        .await
        .status,
        409
    );
    let promoted = f
        .ok(
            "POST",
            "/settings/model-defaults/memory.rerank",
            0,
            json!({}),
        )
        .await;
    assert_eq!(promoted["revision"], 1);
    let expected = rerank(&f);
    assert_eq!(promoted["assignment"], expected);
    let listed = f
        .ok("GET", "/settings/model-defaults", 0, Value::Null)
        .await;
    assert_eq!(listed["defaults"].as_array().unwrap().len(), 1);

    // Another project of the account follows; another account does not.
    let other = Fixture::seed(f.pool.clone(), Fake::new(), Some(f.scope.tenant_id)).await;
    let stranger = Fixture::seed(f.pool.clone(), Fake::new(), None).await;
    let context = RuntimeAuthority::owned_fixture(f.pool.clone());
    assert!(defaults::reconcile(&context).await.unwrap() >= 2);
    assert_eq!(defaults::reconcile(&context).await.unwrap(), 0);
    assert_eq!(active(&other).await, (expected.clone(), Some(1)));
    assert_eq!(active(&f).await, (expected.clone(), Some(1)));
    let history: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_provider_history WHERE binding_id=$1 AND surface='memory.rerank'")
        .bind(other.scope.binding_id).fetch_one(&f.pool).await.unwrap();
    assert_eq!(history, 1);
    let none: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_provider_assignments WHERE binding_id=$1")
            .bind(stranger.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(none, 0);
    // The follower got a spend policy from the account and is ready to call.
    let surfaces = other
        .ok("GET", "/settings/model-surfaces", 0, Value::Null)
        .await;
    assert_eq!(surfaces["surfaces"][1]["state"], "ready", "{surfaces}");
    apply(&other, expected.clone()).await;
    assert_eq!(other.fake.calls.load(Ordering::SeqCst), 1);

    // A project's own change sticks until the default changes again.
    apply(&other, json!({"state":"deterministic"})).await;
    defaults::reconcile(&context).await.unwrap();
    assert_eq!(active(&other).await.0, json!({"state":"deterministic"}));
    let again = f
        .ok(
            "POST",
            "/settings/model-defaults/memory.rerank",
            1,
            json!({}),
        )
        .await;
    assert_eq!(again["revision"], 2);
    defaults::reconcile(&context).await.unwrap();
    assert_eq!(active(&other).await, (expected, Some(2)));
}

/// The read-only check of docs/ops/ranking-model.md. The public copy of this
/// crate has no such doc, so scripts/tests/test_memory_providers.py compares them.
const RANKING_MODELS_IN_USE: &str = r"
SELECT 'account default' AS used_by, coalesce(d.assignment->'selection'->>'model','none') AS model, count(*)
FROM memory_account_model_defaults d JOIN memory_facade_accounts c ON c.id=d.account_id
WHERE d.surface='memory.rerank' AND c.revoked_at IS NULL
GROUP BY 1,2
UNION ALL
SELECT 'project', coalesce(a.active->'selection'->>'model','none'), count(*)
FROM memory_provider_assignments a JOIN memory_facade_bindings b ON b.id=a.binding_id
JOIN memory_facade_accounts c ON c.id=b.account_id
WHERE a.surface='memory.rerank' AND b.revoked_at IS NULL AND c.revoked_at IS NULL
GROUP BY 1,2
ORDER BY 1,2
";

async fn ranking_models_in_use(pool: &PgPool) -> Vec<(String, String, i64)> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SET TRANSACTION READ ONLY")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query_as(RANKING_MODELS_IN_USE)
        .fetch_all(&mut *tx)
        .await
        .unwrap()
}

/// EX-310: after a switch back, the other projects keep the cheaper model
/// until the worker reaches them. An older release must not start before that.
#[tokio::test]
async fn the_documented_check_sees_projects_that_have_not_followed_a_switch_yet() {
    const LITE: &str = "voyageai/rerank-3-lite";
    let f = Fixture::new().await;
    f.policies(true).await;
    let other = Fixture::seed(f.pool.clone(), Fake::new(), Some(f.scope.tenant_id)).await;
    let gone = Fixture::seed(f.pool.clone(), Fake::new(), Some(f.scope.tenant_id)).await;
    let mut lite = rerank(&f);
    let wanted = lite["selection"]["model"].as_str().unwrap().to_owned();
    lite["selection"]["model"] = json!(LITE);
    sqlx::query("INSERT INTO memory_account_model_defaults(account_id,surface,revision,assignment,source_binding_id) VALUES($1,'memory.rerank',1,$2,$3)")
        .bind(f.scope.tenant_id).bind(&lite).bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    let context = RuntimeAuthority::owned_fixture(f.pool.clone());
    while defaults::reconcile(&context).await.unwrap() > 0 {}
    // A project that was removed keeps its last model and never ranks again.
    sqlx::query("UPDATE memory_facade_bindings SET revoked_at=now() WHERE id=$1")
        .bind(gone.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    let row = |used_by: &str, model: &str, n| (used_by.to_owned(), model.to_owned(), n);
    // The global memory, `f` and `other`.
    assert_eq!(
        ranking_models_in_use(&f.pool).await,
        [row("account default", LITE, 1), row("project", LITE, 3)]
    );

    // The switch back, from the project the page is connected to.
    apply(&f, rerank(&f)).await;
    f.ok(
        "POST",
        "/settings/model-defaults/memory.rerank",
        1,
        json!({}),
    )
    .await;
    assert_eq!(active(&other).await.0, lite);
    let mut early = ranking_models_in_use(&f.pool).await;
    early.sort();
    let mut expected = [
        row("account default", &wanted, 1),
        row("project", &wanted, 1),
        row("project", LITE, 2),
    ];
    expected.sort();
    assert_eq!(early, expected);

    while defaults::reconcile(&context).await.unwrap() > 0 {}
    assert_eq!(
        ranking_models_in_use(&f.pool).await,
        [
            row("account default", &wanted, 1),
            row("project", &wanted, 3)
        ]
    );
}
