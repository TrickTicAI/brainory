use super::*;
use futures_util::StreamExt;

async fn response(f: &Fixture) -> Response {
    let mut request = Request::builder()
        .uri("/api/memory/v1/data/downloads/synthetic")
        .header("authorization", format!("Bearer {}", f.token))
        .header("x-memory-binding", f.binding.scope.binding_id.to_string())
        .body(Body::empty())
        .unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo("127.0.0.1:4567".parse::<SocketAddr>().unwrap()));
    router(f.bridge.clone()).oneshot(request).await.unwrap()
}
#[tokio::test]
async fn download_streams_binary_without_json_and_rechecks_every_chunk() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let server = upstream::server().await;
    let f = fixture(&pool, &server.url).await;
    let reply = response(&f).await;
    assert_eq!(reply.status(), StatusCode::OK);
    assert_eq!(reply.headers()["content-type"], "application/octet-stream");
    assert_eq!(reply.headers()["x-memory-policy-epochs"], "[1,1,1]");
    let bytes = to_bytes(reply.into_body(), 65536).await.unwrap();
    assert_eq!(bytes.as_ref(), b"part-onepart-two");
    server.backend.change(|d| {
        assert_eq!(d.seen.len(), 2);
        assert_eq!(d.seen[1].stream_cursor.as_deref(), Some("second"));
    });
    let mut stream = response(&f).await.into_body().into_data_stream();
    assert_eq!(stream.next().await.unwrap().unwrap().as_ref(), b"part-one");
    server.backend.change(|d| d.fence.deletion_watermark += 1);
    assert!(stream.next().await.unwrap().is_err());
}
