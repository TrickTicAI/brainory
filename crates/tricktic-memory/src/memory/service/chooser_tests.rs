//! EX-185: the owner's switch for the task-start chooser.
use super::ade_routes_tests::{owner, Owner};
use super::*;

async fn call(
    o: &Owner,
    method: &str,
    revision: Option<i64>,
    key: &str,
    body: Value,
) -> (u16, Value) {
    let reply = Box::pin(o.authority.execute(Dispatch {
        contract_version: ADAPTER_VERSION.into(),
        request_id: Uuid::new_v4(),
        scope: o.scope.clone(),
        fence: o.fence.clone(),
        method: method.into(),
        path: "/api/memory/v1/task-start-chooser".into(),
        query: None,
        body,
        idempotency_key: (!key.is_empty()).then(|| key.to_owned()),
        expected_revision: revision.map(|r| r.to_string()),
        stream_cursor: None,
    }))
    .await;
    match reply {
        Ok(reply) => (reply.status, reply.body),
        Err(failure) => (failure.status.as_u16(), json!({"code":failure.code})),
    }
}

#[tokio::test]
async fn mem185_the_switch_is_off_owner_revisioned_and_replayable() {
    let o = owner("global_user").await;
    let (status, before) = call(&o, "GET", None, "", Value::Null).await;
    assert_eq!(
        (status, &before["enabled"], &before["revision"]),
        (200, &json!(false), &json!(0)),
        "{before}"
    );
    let on = json!({"enabled":true});
    let (status, _) = call(&o, "PUT", Some(0), "c0", json!({"enabled":true,"extra":1})).await;
    assert_eq!(status, 400, "unknown fields are refused");
    let (status, saved) = call(&o, "PUT", Some(0), "c1", on.clone()).await;
    assert_eq!(
        (status, &saved["enabled"], &saved["revision"]),
        (200, &json!(true), &json!(1)),
        "{saved}"
    );
    let (_, replay) = call(&o, "PUT", Some(0), "c1", on.clone()).await;
    assert_eq!(replay, saved, "the same key replays the first answer");
    let (status, _) = call(&o, "PUT", Some(0), "c2", on.clone()).await;
    assert_eq!(status, 409, "a stale revision is refused");
    let (status, off) = call(&o, "PUT", Some(1), "c3", json!({"enabled":false})).await;
    assert_eq!(
        (status, &off["enabled"], &off["revision"]),
        (200, &json!(false), &json!(2)),
        "{off}"
    );
}

#[tokio::test]
async fn mem185_only_the_owner_on_global_memory_sets_it() {
    let o = owner("project").await;
    let (status, _) = call(&o, "GET", None, "", Value::Null).await;
    assert_eq!(status, 403);
    let (status, _) = call(&o, "PUT", Some(0), "p1", json!({"enabled":true})).await;
    assert_eq!(status, 403);
}
