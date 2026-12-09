use super::*;
use axum::body::Body;
use tower::ServiceExt;

/// Worker heartbeats are process-wide rows; tests that write or judge them
/// take turns.
pub(super) static HEARTBEATS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn runtime_health_requires_recent_worker_and_reachable_database() {
    let _heartbeats = HEARTBEATS.lock().await;
    let (pool, _scratch) = crate::db::scratch::ScratchDatabase::migrated("runtimehealth").await;
    let a = Authority::new(pool.clone());
    let instance = Uuid::new_v4();
    assert_eq!(
        runtime_health(State(a.clone())).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    crate::memory::jobs::startup::beat(&pool, instance)
        .await
        .unwrap();
    let response = a
        .clone()
        .router()
        .oneshot(
            axum::http::Request::builder()
                .uri("/health/runtime")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    for interval in ["-60 seconds", "60 seconds"] {
        sqlx::query("UPDATE memory_runtime_heartbeats SET last_seen=clock_timestamp()+$2::text::interval WHERE instance_id=$1")
            .bind(instance).bind(interval).execute(&pool).await.unwrap();
        assert_eq!(
            runtime_health(State(a.clone())).await,
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
    sqlx::query("DELETE FROM memory_runtime_heartbeats WHERE instance_id=$1")
        .bind(instance)
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    assert_eq!(
        runtime_health(State(a)).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
}

pub(super) async fn fixture() -> (Authority, Scope, Fence, String, String) {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let user: Uuid = sqlx::query_scalar(
        "INSERT INTO users(display_name) VALUES('synthetic service owner') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let authority = Uuid::new_v4();
    let tenant = Uuid::new_v4();
    let binding = Uuid::new_v4();
    let actor = Uuid::new_v4();
    let grant = Uuid::new_v4();
    let scope = Scope {
        tenant_id: tenant,
        actor_id: actor,
        installation_id: Uuid::new_v4(),
        authority_id: authority,
        authority_epoch: 1,
        binding_id: binding,
        binding_revision: 1,
        repository_id: Some(Uuid::new_v4()),
        scope_type: "project".into(),
        upstream_owner_id: "fixture-owner".into(),
        upstream_project_id: "fixture-project".into(),
        actor_kind: ActorKind::Owner,
        grant_revision: 1,
        capabilities: vec!["memory.inspect".into(), "recall".into()],
        sensitivities: vec!["normal".into()],
        read_only: true,
    };
    sqlx::query("INSERT INTO memory_facade_authorities(id,installation_id,base_url,epoch) VALUES($1,$2,'http://127.0.0.1:1',1)").bind(authority).bind(scope.installation_id).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES($1,$2,$3,'fixture-owner')").bind(tenant).bind(user).bind(authority).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,'project','fixture-project')").bind(binding).bind(tenant).bind(scope.repository_id).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,expires_at) VALUES($1,$2,$3,'owner',$1,$4,$5,now()+interval '1 hour')").bind(grant).bind(binding).bind(actor).bind(&scope.capabilities).bind(&scope.sensitivities).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode) VALUES($1,true,ARRAY[1,1,1],1,true,'read_only')").bind(binding).execute(&pool).await.unwrap();
    let ade_token = Uuid::new_v4().to_string();
    let agent_token = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO memory_service_credentials(id,grant_id,token_hash,expires_at) VALUES($1,$2,$3,now()+interval '1 hour')").bind(Uuid::new_v4()).bind(grant).bind(crate::auth::hash_secret(&ade_token)).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,token_hash,credential_id,capabilities,sensitivities,expires_at) VALUES($1,$2,$3,'agent',$4,$1,ARRAY['recall'],ARRAY['normal'],now()+interval '1 hour')").bind(Uuid::new_v4()).bind(binding).bind(Uuid::new_v4()).bind(crate::auth::hash_secret(&agent_token)).execute(&pool).await.unwrap();
    let fence = Fence {
        policy_epochs: vec![1, 1, 1],
        permission_revision: 1,
        deletion_watermark: 0,
        mode: Mode::ReadOnly,
        paused: false,
    };
    (Authority::new(pool), scope, fence, ade_token, agent_token)
}
pub(super) async fn request(a: &Authority, path: &str, token: &str, body: Value) -> Response {
    a.clone()
        .router()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri(path)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}
#[tokio::test]
async fn credentials_are_separate_scope_is_authority_owned_and_revocation_is_current() {
    let (a, scope, _, ade, agent) = fixture().await;
    let body = json!(Negotiation {
        contract_version: ADAPTER_VERSION.into(),
        scope: scope.clone()
    });
    assert_eq!(
        request(&a, "/api/v1/memory/ade/negotiate", &agent, body.clone())
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(&a, "/api/v1/memory/ade/negotiate", &ade, body.clone())
            .await
            .status(),
        StatusCode::OK
    );
    let mut forged = body.clone();
    forged["scope"]["tenant_id"] = json!(Uuid::new_v4());
    assert_eq!(
        request(&a, "/api/v1/memory/ade/negotiate", &ade, forged)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let mut h = HeaderMap::new();
    h.insert(
        header::AUTHORIZATION,
        format!("Bearer {ade}").parse().unwrap(),
    );
    assert!(a.principal(&h, false).await.is_err());
    h.insert(
        header::AUTHORIZATION,
        format!("Bearer {agent}").parse().unwrap(),
    );
    assert_eq!(
        a.principal(&h, false).await.unwrap().scope.actor_kind,
        ActorKind::Agent
    );
    h.insert(
        "x-memory-binding",
        Uuid::new_v4().to_string().parse().unwrap(),
    );
    assert!(a.principal(&h, false).await.is_err());
    sqlx::query("UPDATE memory_service_credentials SET revoked_at=now() WHERE token_hash=$1")
        .bind(crate::auth::hash_secret(&ade))
        .execute(&a.pool)
        .await
        .unwrap();
    assert_eq!(
        request(&a, "/api/v1/memory/ade/negotiate", &ade, body)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
}
#[tokio::test]
async fn adapter_dispatch_reads_owned_items_and_rejects_stale_fences_and_scope_overrides() {
    let (a, scope, fence, ade, _) = fixture().await;
    let r = Dispatch {
        contract_version: ADAPTER_VERSION.into(),
        request_id: Uuid::new_v4(),
        scope,
        fence,
        method: "GET".into(),
        path: "/api/v1/memory/items".into(),
        query: None,
        body: Value::Null,
        idempotency_key: None,
        expected_revision: None,
        stream_cursor: None,
    };
    assert_eq!(
        request(&a, "/api/v1/memory/ade/dispatch", &ade, json!(r))
            .await
            .status(),
        StatusCode::OK
    );
    let mut stale = json!(r);
    stale["fence"]["permission_revision"] = json!(2);
    assert_eq!(
        request(&a, "/api/v1/memory/ade/dispatch", &ade, stale)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let mut forged = json!(r);
    forged["query"] = json!(format!("tenant_id={}", Uuid::new_v4()));
    assert_eq!(
        request(&a, "/api/v1/memory/ade/dispatch", &ade, forged)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    // The ADE's scorecard goes through the real adapter contract, scoped grant,
    // catalog and feature router; it must not fabricate scores without evidence.
    let mut scorecard = r.clone();
    scorecard.path = "/api/v1/memory/scorecard".into();
    scorecard.query = Some("days=7".into());
    let response = request(&a, "/api/v1/memory/ade/dispatch", &ade, json!(scorecard)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 65536)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        body["body"]["definitions_version"],
        super::super::quality::scorecard::DEFINITIONS_VERSION
    );
    assert!(body["body"]["today"]["scores"]["overall"].is_null());
    assert_eq!(body["body"]["rolling"]["7"]["overall"]["sample_days"], 0);
    let caps = a.capabilities(r.scope, r.fence).await.unwrap();
    assert!(!caps.inventory_complete);
    assert!(caps.controls_version.is_none());
}
