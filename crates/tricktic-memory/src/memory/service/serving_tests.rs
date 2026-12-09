//! `serving` mode over HTTP: only operator-enabled real bindings are admitted,
//! with the existing credential, Scope and Fence checks unchanged.
use super::tests::request;
use super::*;
use crate::memory::runtime_authority::RuntimeAuthority;
use tower::ServiceExt;

struct Real {
    pool: sqlx::PgPool,
    scope: Scope,
    ade: String,
    agent: String,
}

async fn real_binding() -> Real {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let user: Uuid = sqlx::query_scalar(
        "INSERT INTO users(display_name) VALUES('synthetic serving owner') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let (authority, tenant, binding, actor, grant) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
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
        upstream_owner_id: "real-owner".into(),
        upstream_project_id: "real-project".into(),
        actor_kind: ActorKind::Owner,
        grant_revision: 1,
        capabilities: vec!["memory.inspect".into(), "recall".into()],
        sensitivities: vec!["normal".into()],
        read_only: true,
    };
    sqlx::query("INSERT INTO memory_facade_authorities(id,installation_id,base_url,epoch) VALUES($1,$2,'http://127.0.0.1:1',1)").bind(authority).bind(scope.installation_id).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES($1,$2,$3,'real-owner')").bind(tenant).bind(user).bind(authority).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,'project','real-project')").bind(binding).bind(tenant).bind(scope.repository_id).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,expires_at) VALUES($1,$2,$3,'owner',$1,$4,$5,now()+interval '1 hour')").bind(grant).bind(binding).bind(actor).bind(&scope.capabilities).bind(&scope.sensitivities).execute(&pool).await.unwrap();
    // The state an import leaves: real, off, paused and not restore-ready.
    sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode,paused) VALUES($1,false,ARRAY[1,1,1],1,false,'off',true)").bind(binding).execute(&pool).await.unwrap();
    let ade = Uuid::new_v4().to_string();
    let agent = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO memory_service_credentials(id,grant_id,token_hash,expires_at) VALUES($1,$2,$3,now()+interval '1 hour')").bind(Uuid::new_v4()).bind(grant).bind(crate::auth::hash_secret(&ade)).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,token_hash,credential_id,capabilities,sensitivities,expires_at) VALUES($1,$2,$3,'agent',$4,$1,ARRAY['recall','remember'],ARRAY['normal'],now()+interval '1 hour')").bind(Uuid::new_v4()).bind(binding).bind(Uuid::new_v4()).bind(crate::auth::hash_secret(&agent)).execute(&pool).await.unwrap();
    Real {
        pool,
        scope,
        ade,
        agent,
    }
}

async fn get(a: &Authority, path: &str, token: &str) -> Response {
    a.clone()
        .router()
        .oneshot(
            axum::http::Request::builder()
                .uri(path)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn text(response: Response) -> String {
    String::from_utf8(
        axum::body::to_bytes(response.into_body(), 65536)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap()
}

#[tokio::test]
async fn serving_admits_only_operator_enabled_real_bindings_with_current_checks() {
    let r = real_binding().await;
    let serving = Authority::with_context(RuntimeAuthority::serving(r.pool.clone()));
    let fixture = Authority::new(r.pool.clone());
    let negotiate = json!(Negotiation {
        contract_version: ADAPTER_VERSION.into(),
        scope: r.scope.clone()
    });
    // Closed until the operator enables it.
    for token in [&r.ade] {
        assert_eq!(
            request(
                &serving,
                "/api/v1/memory/ade/negotiate",
                token,
                negotiate.clone()
            )
            .await
            .status(),
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        get(&serving, "/api/memory/v1/binding", &r.agent)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );

    assert_eq!(
        serving::enable(&r.pool, r.scope.binding_id, false)
            .await
            .unwrap(),
        "learn"
    );
    let fence = Fence {
        policy_epochs: vec![2, 1, 1],
        permission_revision: 1,
        deletion_watermark: 0,
        mode: Mode::Learn,
        paused: false,
    };
    assert_eq!(
        request(
            &serving,
            "/api/v1/memory/ade/negotiate",
            &r.ade,
            negotiate.clone()
        )
        .await
        .status(),
        StatusCode::OK
    );
    // A fixture process never serves a real binding.
    assert_eq!(
        request(
            &fixture,
            "/api/v1/memory/ade/negotiate",
            &r.ade,
            negotiate.clone()
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    // ADE reads through the adapter; stale Fences and scope overrides fail.
    let dispatch = Dispatch {
        contract_version: ADAPTER_VERSION.into(),
        request_id: Uuid::new_v4(),
        scope: r.scope.clone(),
        fence: fence.clone(),
        method: "GET".into(),
        path: "/api/v1/memory/items".into(),
        query: None,
        body: Value::Null,
        idempotency_key: None,
        expected_revision: None,
        stream_cursor: None,
    };
    assert_eq!(
        request(
            &serving,
            "/api/v1/memory/ade/dispatch",
            &r.ade,
            json!(dispatch)
        )
        .await
        .status(),
        StatusCode::OK
    );
    let mut stale = json!(dispatch);
    stale["fence"]["policy_epochs"] = json!([1, 1, 1]);
    assert_eq!(
        request(&serving, "/api/v1/memory/ade/dispatch", &r.ade, stale)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let mut forged = json!(dispatch);
    forged["scope"]["tenant_id"] = json!(Uuid::new_v4());
    assert_eq!(
        request(&serving, "/api/v1/memory/ade/dispatch", &r.ade, forged)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    // Agents reach their own binding, and writes reach the store's own checks
    // instead of the fixture-only coverage refusal.
    let binding = get(&serving, "/api/memory/v1/binding", &r.agent).await;
    assert_eq!(binding.status(), StatusCode::OK);
    let capture = request(
        &serving,
        "/api/memory/v1/capture/boundary",
        &r.agent,
        json!({"version":1,"source_id":Uuid::new_v4(),"observation_id":Uuid::new_v4(),"generation":Uuid::new_v4(),"end":0,"uncertain":true}),
    )
    .await;
    assert!(!text(capture).await.contains("coverage_incomplete"));
    // Unknown, revoked and expired credentials are refused.
    assert_eq!(
        get(
            &serving,
            "/api/memory/v1/binding",
            &Uuid::new_v4().to_string()
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    sqlx::query("UPDATE memory_facade_grants SET expires_at=clock_timestamp()-interval '1 second' WHERE token_hash=$1")
        .bind(crate::auth::hash_secret(&r.agent)).execute(&r.pool).await.unwrap();
    assert_eq!(
        get(&serving, "/api/memory/v1/binding", &r.agent)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    sqlx::query(
        "UPDATE memory_service_credentials SET revoked_at=clock_timestamp() WHERE token_hash=$1",
    )
    .bind(crate::auth::hash_secret(&r.ade))
    .execute(&r.pool)
    .await
    .unwrap();
    assert_eq!(
        request(&serving, "/api/v1/memory/ade/negotiate", &r.ade, negotiate)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn operator_command_closes_real_bindings_and_never_touches_fixtures() {
    let r = real_binding().await;
    let serving = Authority::with_context(RuntimeAuthority::serving(r.pool.clone()));
    serving::enable(&r.pool, r.scope.binding_id, true)
        .await
        .unwrap();
    assert_eq!(
        get(&serving, "/api/memory/v1/binding", &r.agent)
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        serving::disable(&r.pool, r.scope.binding_id).await.unwrap(),
        "off"
    );
    assert_eq!(
        get(&serving, "/api/memory/v1/binding", &r.agent)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let (fixture, fixture_scope, _, _, _) = super::tests::fixture().await;
    assert!(
        serving::enable(&fixture.pool, fixture_scope.binding_id, false)
            .await
            .is_err()
    );
    assert!(serving::enable(&r.pool, Uuid::new_v4(), false)
        .await
        .is_err());
}
