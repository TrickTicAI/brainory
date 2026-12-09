use super::*;
use crate::memory::control_plane::VERSION;
use axum::body::to_bytes;

const ENDPOINT: &str = "/api/v1/memory/ade/restrictions";

async fn call(a: &Authority, token: &str, body: Value) -> (StatusCode, Value) {
    let response = tests::request(a, ENDPOINT, token, body).await;
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 256 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn private_restriction_transport_preserves_fences_retries_and_activation_denial() {
    let (a, mut s, f, service, agent) = tests::fixture().await;
    s.capabilities.push("memory.manage_policy".into());
    s.read_only = false;
    sqlx::query(
        "UPDATE memory_facade_grants SET capabilities=$2,read_only=false WHERE actor_id=$1",
    )
    .bind(s.actor_id)
    .bind(&s.capabilities)
    .execute(&a.pool)
    .await
    .unwrap();
    let request = json!({"contract_version":VERSION,"request_id":Uuid::new_v4(),
        "scope":s,"fence":f,"operation":{"kind":"restrict","mode":"off","paused":true}});
    assert_eq!(
        call(&a, &agent, request.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    let mut forged = request.clone();
    forged["scope"]["actor_id"] = json!(Uuid::new_v4());
    assert_eq!(call(&a, &service, forged).await.0, StatusCode::FORBIDDEN);
    let mut future = request.clone();
    future["contract_version"] = json!("future");
    assert_eq!(call(&a, &service, future).await.0, StatusCode::BAD_REQUEST);
    let (status, reply) = call(&a, &service, request.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reply["admission_fence"], json!(f));
    assert_eq!(reply["body"]["admission_fence"], json!(f));
    assert_eq!(reply["body"]["resulting_fence"], reply["observed_fence"]);
    assert_eq!(reply["observed_fence"]["policy_epochs"], json!([2, 1, 1]));
    assert_eq!(
        call(&a, &service, request.clone()).await.0,
        StatusCode::CONFLICT
    );
    let mut retry = request.clone();
    retry["fence"] = reply["observed_fence"].clone();
    let (status, replay) = call(&a, &service, retry.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(replay["body"], reply["body"]);
    assert_eq!(replay["admission_fence"], reply["observed_fence"]);
    let mut activate = retry.clone();
    activate["request_id"] = json!(Uuid::new_v4());
    activate["operation"] = json!({"kind":"restrict","mode":"learn","paused":false});
    assert_eq!(call(&a, &service, activate).await.0, StatusCode::FORBIDDEN);
    let mut inspect = retry.clone();
    inspect["operation"] = json!({"kind":"inspect"});
    let (status, observed) = call(&a, &service, inspect).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(observed["body"]["inventory_complete"], false);
    let fence: Fence = serde_json::from_value(reply["observed_fence"].clone()).unwrap();
    let capabilities = a.capabilities(s.clone(), fence).await.unwrap();
    assert!(capabilities.controls_version.is_none());
    assert!(!capabilities.inventory_complete);
    sqlx::query(
        "UPDATE memory_service_credentials SET revoked_at=clock_timestamp() WHERE token_hash=$1",
    )
    .bind(crate::auth::hash_secret(&service))
    .execute(&a.pool)
    .await
    .unwrap();
    assert_eq!(call(&a, &service, retry).await.0, StatusCode::FORBIDDEN);
}
