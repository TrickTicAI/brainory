use super::*;
use memory_protocol::memory::{Dispatch, ADAPTER_VERSION};

#[tokio::test]
async fn facade_envelope_reaches_scoped_graph_and_checks_owner_revision() {
    if skip() {
        return;
    }
    let f = fixture().await;
    f.seed(&f.reference, &["Database", "Service"]).await;
    let mut request = Dispatch {
        contract_version: ADAPTER_VERSION.into(),
        request_id: Uuid::new_v4(),
        scope: f.scope.clone(),
        fence: f.fence.clone(),
        method: "GET".into(),
        path: "/api/v1/memory/graph/clusters".into(),
        query: Some("limit=24&top_member_limit=6".into()),
        body: Value::Null,
        idempotency_key: None,
        expected_revision: None,
        stream_cursor: None,
    };
    let result = f.graph.store.dispatch(request.clone()).await.unwrap();
    assert_eq!(result.body["clusters"][0]["entity_count"], 2);
    assert_eq!(
        result.body["clusters"][0]["count_scope"],
        "authorized_scope"
    );
    for query in [
        "limit=1&limit=2",
        "limit=101",
        "scope_id=another-project",
        "top_member_limit=7",
    ] {
        request.query = Some(query.into());
        assert!(f.graph.store.dispatch(request.clone()).await.is_err());
    }
    let id = f.id("Database").await;
    request.query = None;
    request.method = "PATCH".into();
    request.path = format!("/api/memory/v1/entities/{id}");
    request.body = json!({"canonical_name":"Scratch Database","expected_revision":1});
    request.idempotency_key = Some("rename-envelope".into());
    assert!(matches!(
        f.graph.store.dispatch(request.clone()).await,
        Err(Error::Conflict)
    ));
    request.expected_revision = Some("1".into());
    let result = f.graph.store.dispatch(request.clone()).await.unwrap();
    assert_eq!(result.body["revision"], 2);
    assert_eq!(
        f.graph.store.dispatch(request).await.unwrap().body,
        result.body
    );
}
