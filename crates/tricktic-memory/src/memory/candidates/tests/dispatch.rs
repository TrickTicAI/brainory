use super::*;
use memory_protocol::memory::{Dispatch, ADAPTER_VERSION};
fn request(f: &Fixture, method: &str, path: &str, body: Value, key: &str) -> Dispatch {
    Dispatch {
        contract_version: ADAPTER_VERSION.into(),
        request_id: Uuid::new_v4(),
        scope: f.scope.clone(),
        fence: f.fence.clone(),
        method: method.into(),
        path: format!("/api/v1/memory/{path}"),
        query: None,
        body,
        idempotency_key: Some(key.into()),
        expected_revision: None,
        stream_cursor: None,
    }
}
#[tokio::test]
async fn owner_adapter_create_list_detail_review_preserves_source_shape() {
    let f = empty_fixture().await;
    let body = json!({"title":"Owner candidate","content":"A synthetic durable observation","scope":{"type":"project","id":"fixture-project"},"sources":[{"type":"manual","id":"fixture-note"}]});
    let r = request(&f, "POST", "candidates", body, "create");
    let created = f.store.dispatch_writes(r.clone()).await.unwrap();
    assert_eq!(created.body, f.store.dispatch_writes(r).await.unwrap().body);
    assert_eq!(created.body["candidate"]["title"], "Owner candidate");
    let id = created.body["candidate"]["id"].as_str().unwrap();
    let mut list = request(&f, "GET", "candidates", Value::Null, "");
    list.query = Some("limit=1&status=pending".into());
    assert_eq!(
        f.store.dispatch_writes(list).await.unwrap().body["items"][0]["id"],
        id
    );
    let detail = f
        .store
        .dispatch_writes(request(
            &f,
            "GET",
            &format!("candidates/{id}"),
            Value::Null,
            "",
        ))
        .await
        .unwrap();
    assert_eq!(detail.body["sources"][0]["type"], "manual");
    let reviewed = f
        .store
        .dispatch_writes(request(
            &f,
            "POST",
            &format!("candidates/{id}/promote"),
            json!({"expected_revision":1}),
            "promote",
        ))
        .await
        .unwrap();
    assert_eq!(reviewed.body["candidate"]["status"], "promoted");
    assert!(reviewed.receipt_id.is_some());
}
#[tokio::test]
async fn correction_cannot_lower_target_sensitivity() {
    let mut f = empty_fixture().await;
    f.record.sensitivity = "internal".into();
    import(&f, vec![version(f.record.clone())]).await.unwrap();
    let mut p = proposal(&f);
    p.record.sensitivity = "normal".into();
    p.target = Some(Target {
        id: f.record.id.clone(),
        revision: 1,
    });
    assert_eq!(
        f.store
            .create_candidate(&f.scope, &f.fence, "lower", p)
            .await
            .unwrap_err(),
        Error::Conflict
    );
}
