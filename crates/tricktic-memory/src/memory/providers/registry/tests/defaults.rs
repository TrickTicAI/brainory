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
