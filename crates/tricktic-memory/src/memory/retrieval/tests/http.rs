use super::*;
use axum::{routing::post, Json, Router};
#[tokio::test]
async fn real_http_route_to_store_installed_client_fixtures() {
    let f = fixture().await;
    let expected = f.record.id.clone();
    let template = request(&f, "/api/v1/memory/mcp", Value::Null);
    let engine = f.retrieval;
    // Disposable adapter binds its principal server-side. No caller Scope is
    // accepted, and no production router or database participates.
    let app = Router::new().route(
        "/api/v1/memory/mcp",
        post(move |Json(body): Json<Value>| {
            let engine = engine.clone();
            let mut r = template.clone();
            r.body = body;
            async move { Json(engine.dispatch_retrieval(r).await.unwrap().body) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::new();
    for fixture in [
        include_str!("../../mcp/fixtures/current.json"),
        include_str!("../../mcp/fixtures/previous.json"),
    ] {
        let body: Value = serde_json::from_str(fixture).unwrap();
        let r: Value = client
            .post(format!("http://{addr}/api/v1/memory/mcp"))
            .json(&body)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let payload = if body["method"] == "recall" {
            &r["result"]
        } else {
            &r["result"]["structuredContent"]
        };
        assert_eq!(payload["recall"]["interface"], "metrix.memory.mcp.v1");
        assert_eq!(payload["recall"]["memory_item_ids"][0], expected);
        assert_eq!(
            payload["recall"]["items"][0]["requires_confirmation"],
            false
        );
    }
    task.abort();
    let _ = task.await;
}
