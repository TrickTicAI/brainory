use super::*;
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::post,
    Json, Router,
};
use memory_protocol::memory::{Dispatch, ADAPTER_VERSION};
#[tokio::test]
async fn actual_http_context_endpoint_enforces_principal_and_budget() {
    let f = fixture().await;
    async fn endpoint(
        State((c, s, f)): State<(Context, Scope, Fence)>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> std::result::Result<Json<Value>, StatusCode> {
        if headers.get("authorization").and_then(|h| h.to_str().ok())
            != Some("Bearer synthetic-context-test")
        {
            return Err(StatusCode::UNAUTHORIZED);
        }
        c.dispatch(Dispatch {
            contract_version: ADAPTER_VERSION.into(),
            request_id: Uuid::new_v4(),
            method: "POST".into(),
            path: "/api/v1/memory/context-pack".into(),
            query: None,
            body,
            scope: s,
            fence: f,
            idempotency_key: Some("http-fixture".into()),
            expected_revision: None,
            stream_cursor: None,
        })
        .await
        .map(|r| Json(r.body))
        .map_err(|_| StatusCode::BAD_REQUEST)
    }
    let app = Router::new()
        .route("/context-pack", post(endpoint))
        .with_state((f.context.clone(), f.scope.clone(), f.fence.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::new();
    let url = format!("http://{addr}/context-pack");
    assert_eq!(
        client
            .post(&url)
            .json(&f.request())
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let response = client
        .post(&url)
        .bearer_auth("synthetic-context-test")
        .json(&f.request())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let pack: TaskContextPack = response.json().await.unwrap();
    assert_eq!(pack.budget.max_tokens, 4000);
    let mut legacy = json!(f.request());
    legacy.as_object_mut().unwrap().remove("repository");
    legacy.as_object_mut().unwrap().remove("profile");
    // Same normalized request is the original exact idempotent context.
    let response = client
        .post(&url)
        .bearer_auth("synthetic-context-test")
        .json(&legacy)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.json::<TaskContextPack>().await.unwrap(), pack);
    let mut invalid = f.request();
    invalid.max_tokens = 16001;
    assert_eq!(
        client
            .post(url)
            .bearer_auth("synthetic-context-test")
            .json(&invalid)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    server.abort();
}

#[tokio::test]
async fn context_receipt_preserves_explicit_caller_session() {
    let f = fixture().await;
    let session = Uuid::new_v4();
    let mut q = f.request();
    q.session_id = Some(session);
    f.context
        .compose(&f.scope, &f.fence, "linked-context", q)
        .await
        .unwrap();
    let stored: Option<Uuid> =
        sqlx::query_scalar("SELECT session_id FROM memory_retrieval_receipts WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(stored, Some(session));
}

#[tokio::test]
async fn automatic_pack_is_not_counted_as_deliberate_use() {
    let f = fixture().await;
    // One session asks for a pack and gets one automatically; another only
    // gets one automatically.
    let (asked, offered) = (Uuid::new_v4(), Uuid::new_v4());
    for (key, session, automatic) in [
        ("asked-context", asked, false),
        ("hook-context", asked, true),
        ("offered-context", offered, true),
    ] {
        let mut q = f.request();
        q.session_id = Some(session);
        q.automatic = automatic;
        f.context.compose(&f.scope, &f.fence, key, q).await.unwrap();
    }
    let hooks: Vec<(Uuid, bool)> = sqlx::query_as(
        "SELECT session_id,hook FROM memory_retrieval_receipts WHERE binding_id=$1 ORDER BY created_at",
    )
    .bind(f.scope.binding_id)
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(hooks, [(asked, false), (asked, true), (offered, true)]);
    let now = time::OffsetDateTime::now_utc();
    let inputs: serde_json::Value = sqlx::query_scalar(include_str!("../../quality/inputs.sql"))
        .bind(f.scope.binding_id)
        .bind(now - time::Duration::days(1))
        .bind(now + time::Duration::seconds(1))
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        inputs["live_quality"]["daily"]["deliberate_use"]["sessions_with_deliberate_use"],
        1
    );
}

#[tokio::test]
async fn context_memory_provenance_can_authorize_an_explicit_mark() {
    let mut f = fixture().await;
    f.record.title = f.record.content.clone();
    f.record.summary = f.record.content.clone();
    f.import(vec![f.record.clone()]).await;
    f.scope.capabilities.push("memory.mark_useful".into());
    sqlx::query("UPDATE memory_facade_grants SET capabilities=$2 WHERE id=$1")
        .bind(f.grant)
        .bind(&f.scope.capabilities)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs = vec![2, 1, 1];
    let mut q = f.request();
    q.session_id = Some(Uuid::new_v4());
    q.subject = TaskContextSubject::FreeText {
        text: f.record.content.clone(),
        path_hints: vec![],
    };
    let pack = f
        .context
        .compose(&f.scope, &f.fence, "markable-context", q.clone())
        .await
        .unwrap();
    let entry = &pack.sections.experiential_gotchas.entries[0];
    assert_eq!(entry.memory_item_id, f.record.id);
    let provenance = entry
        .provenance
        .iter()
        .find(|p| p.source_kind == "memory_recall_receipt_v1")
        .unwrap();
    let receipt: Uuid =
        sqlx::query_scalar("SELECT retrieval_id FROM memory_context_packs WHERE pack_id=$1")
            .bind(&pack.pack_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(provenance.source_ref, receipt.to_string());
    assert_eq!(
        f.context
            .compose(&f.scope, &f.fence, "markable-context", q)
            .await
            .unwrap(),
        pack
    );
    let saved = crate::memory::feedback::Feedback::new(f.store.clone()).tool(&f.scope, &f.fence, "mark-pack",
        &json!({"memory_item_id":entry.memory_item_id,"recall_id":provenance.source_ref,"verdict":"useful"}))
        .await.unwrap();
    assert_eq!(saved["mark_useful"]["source"], "explicit.v1");
}
