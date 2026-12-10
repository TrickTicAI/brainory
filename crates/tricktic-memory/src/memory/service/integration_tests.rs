use super::*;
use axum::body::{to_bytes, Body};
use memory_protocol::{memory::integration as wire, memory_client::*};
use tower::ServiceExt;

const ENDPOINT: &str = "/api/v1/memory/ade/integration";

async fn fixture() -> (Authority, Scope, Fence, String, String) {
    let (a, mut s, mut f, token, agent) = tests::fixture().await;
    s.capabilities.extend([
        "memory.manage_clients".into(),
        "remember".into(),
        wire::CLIENT_CAPABILITY.into(),
        wire::BUSINESS_CAPABILITY.into(),
    ]);
    s.read_only = false;
    f.mode = Mode::Learn;
    f.policy_epochs = vec![2, 2, 2];
    sqlx::query(
        "UPDATE memory_facade_grants SET capabilities=$2,read_only=false WHERE actor_id=$1",
    )
    .bind(s.actor_id)
    .bind(&s.capabilities)
    .execute(&a.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE memory_item_store_state SET mode='learn',policy_epochs=$2 WHERE binding_id=$1",
    )
    .bind(s.binding_id)
    .bind(&f.policy_epochs)
    .execute(&a.pool)
    .await
    .unwrap();
    (a, s, f, token, agent)
}

fn body(s: &Scope, f: &Fence, operation: Value) -> Value {
    json!({"contract_version":wire::VERSION,"request_id":Uuid::new_v4(),"scope":s,"fence":f,"operation":operation})
}

async fn call(a: &Authority, token: &str, request: Value) -> (StatusCode, Value) {
    let response = tests::request(a, ENDPOINT, token, request).await;
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let status = response.status();
    let value = serde_json::from_slice(
        &to_bytes(response.into_body(), 2 * 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    (status, value)
}

async fn get(a: &Authority, token: &str, path: &str) -> (StatusCode, Value) {
    let response = a
        .clone()
        .router()
        .oneshot(
            axum::http::Request::builder()
                .uri(path)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let status = response.status();
    (
        status,
        serde_json::from_slice(
            &to_bytes(response.into_body(), 2 * 1024 * 1024)
                .await
                .unwrap(),
        )
        .unwrap(),
    )
}

#[tokio::test]
async fn integration_bundle_is_pinned_and_service_only() {
    let (a, s, f, token, agent) = fixture().await;
    let path = "/api/v1/memory/client-bundles/current";
    assert_eq!(get(&a, &agent, path).await.0, StatusCode::FORBIDDEN);
    let (status, manifest) = get(&a, &token, path).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(manifest["canonical_bytes"], 498024);
    assert_eq!(manifest["file_count"], 60);
    assert_eq!(manifest["client_protocol_version"], 1);
    let digest = manifest["sha256"].as_str().unwrap();
    let (status, bundle) = get(
        &a,
        &token,
        &format!("/api/v1/memory/client-bundles/{digest}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bundle["manifest"], manifest);
    assert_eq!(bundle["files"], json!(crate::agent_bundle::files()));
    assert_eq!(
        get(&a, &token, "/api/v1/memory/client-bundles/incorrect")
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let request = body(
        &s,
        &f,
        json!({"kind":"pending_delivery","command_id":Uuid::new_v4()}),
    );
    assert_eq!(
        call(&a, &agent, request.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    let mut forged = request.clone();
    forged["scope"]["actor_id"] = json!(Uuid::new_v4());
    assert_eq!(call(&a, &token, forged).await.0, StatusCode::FORBIDDEN);
    let mut stale = request.clone();
    stale["fence"]["deletion_watermark"] = json!(1);
    assert_eq!(call(&a, &token, stale).await.0, StatusCode::CONFLICT);
    let mut unknown = request.clone();
    unknown["contract_version"] = json!("future");
    assert_eq!(call(&a, &token, unknown).await.0, StatusCode::BAD_REQUEST);
    // A normal service credential is insufficient without the integration grant.
    sqlx::query("UPDATE memory_facade_grants SET capabilities=array_remove(capabilities,$2) WHERE actor_id=$1")
        .bind(s.actor_id).bind(wire::CLIENT_CAPABILITY).execute(&a.pool).await.unwrap();
    assert_eq!(get(&a, &token, path).await.0, StatusCode::FORBIDDEN);
    sqlx::query("UPDATE memory_service_credentials SET revoked_at=now() WHERE token_hash=$1")
        .bind(crate::auth::hash_secret(&token))
        .execute(&a.pool)
        .await
        .unwrap();
    assert_eq!(call(&a, &token, request).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn integration_fleet_delivery_retries_ack_and_capture_identity_are_fenced() {
    let (a, s, f, token, _) = fixture().await;
    let host = Uuid::new_v4();
    let daemon = Uuid::new_v4();
    let enroll = json!({"kind":"enroll","host_id":host,"daemon_id":daemon,
        "home":{"path":"/synthetic/owner","account":"fixture","uid":1234},"authority_origin":"http://127.0.0.1:1"});
    let mut wrong_origin = enroll.clone();
    wrong_origin["authority_origin"] = json!("https://wrong.invalid");
    assert_eq!(
        call(&a, &token, body(&s, &f, wrong_origin)).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, enrolled) = call(&a, &token, body(&s, &f, enroll.clone())).await;
    assert_eq!(status, StatusCode::OK);
    let client: Uuid = serde_json::from_value(enrolled["body"]["client_id"].clone()).unwrap();
    assert_eq!(enrolled["scope"], json!(s));
    assert_eq!(enrolled["fence"], json!(f));
    assert_eq!(
        call(&a, &token, body(&s, &f, enroll)).await.1["body"],
        enrolled["body"]
    );
    assert_eq!(
        call(
            &a,
            &token,
            body(
                &s,
                &f,
                json!({"kind":"connection","host_id":host,"daemon_id":daemon,"online":true})
            )
        )
        .await
        .0,
        StatusCode::OK
    );
    // Ordinary actions remain the existing Fleet API/dispatch, not new integration ops.
    let fleet = crate::memory::clients::Fleet::new(a.store.clone());
    let command = fleet
        .request(&s, &f, host, Action::Install, 1, "install-fixture")
        .await
        .unwrap();
    let pending = body(
        &s,
        &f,
        json!({"kind":"pending_delivery","command_id":command}),
    );
    assert_eq!(
        call(&a, &token, pending.clone()).await.1["body"]["delivery"]["daemon_id"],
        json!(daemon)
    );
    let delivery = body(
        &s,
        &f,
        json!({"kind":"delivery","command_id":command,"daemon_id":daemon}),
    );
    let (status, delivered) = call(&a, &token, delivery.clone()).await;
    assert_eq!(status, StatusCode::OK);
    let cmd: Command = serde_json::from_value(delivered["body"].clone()).unwrap();
    assert!(cmd.credential.as_ref().is_some_and(|c| c.token != token));
    let mut wrong = delivery.clone();
    wrong["operation"]["daemon_id"] = json!(Uuid::new_v4());
    assert_eq!(call(&a, &token, wrong).await.0, StatusCode::NOT_FOUND);
    for reason in ["busy", "timeout", "transport_lost"] {
        assert_eq!(call(&a, &token, body(&s, &f, json!({"kind":"delivery_failed","command_id":command,"daemon_id":daemon,"reason":reason}))).await.0, StatusCode::OK);
        assert_eq!(call(&a, &token, delivery.clone()).await.0, StatusCode::OK);
    }

    let observation = wire::Observation {
        id: Uuid::new_v4(),
        repository_id: s.repository_id.unwrap(),
        workspace_id: Uuid::new_v4(),
        host_id: host,
        commit_oid: None,
        branch_ref: None,
        dirty: false,
        source_sequence: 1,
    };
    let workspace = json!({"kind":"bind_workspace","client_id":client,"daemon_id":daemon,"workspace":{
        "root":"/synthetic/repo","file_id":"fixture","provider_session_id":"fixture-session","transcript_roots":["/synthetic/owner/transcripts"],
        "source":{"session_id":Uuid::new_v4(),"observation":observation,"agent":"codex","client_version":1,"run_id":null,"incarnation":Uuid::new_v4(),"lineage":Uuid::new_v4(),"excluded":false,"internal":false}}});
    let (status, bound) = call(&a, &token, body(&s, &f, workspace.clone())).await;
    assert_eq!(status, StatusCode::OK);
    let source: Uuid = serde_json::from_value(bound["body"]["source_id"].clone()).unwrap();
    assert_eq!(bound["fence"], json!(f));
    // Lost-response retry retains the source, rather than creating another one.
    assert_eq!(
        call(&a, &token, body(&s, &f, workspace.clone())).await.1["body"],
        bound["body"]
    );
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_capture_sources WHERE binding_id=$1")
            .bind(s.binding_id)
            .fetch_one(&a.pool)
            .await
            .unwrap();
    assert_eq!(count, 1);
    let mut changed_workspace = workspace;
    changed_workspace["workspace"]["source"]["internal"] = json!(true);
    assert_eq!(
        call(&a, &token, body(&s, &f, changed_workspace)).await.0,
        StatusCode::CONFLICT
    );
    let actor: Uuid = sqlx::query_scalar("SELECT actor_id FROM memory_capture_sources WHERE id=$1")
        .bind(source)
        .fetch_one(&a.pool)
        .await
        .unwrap();
    assert_ne!(actor, s.actor_id);
    let mut next = observation.clone();
    next.id = Uuid::new_v4();
    next.source_sequence = 2;
    let observe = body(
        &s,
        &f,
        json!({"kind":"observe_attested","client_id":client,"daemon_id":daemon,"source_id":source,"observation":next}),
    );
    // Installed-agent resolution uniformly denies absent or unusable client
    // identity; neither mismatch may alter the source observation.
    let mut wrong_client = observe.clone();
    wrong_client["operation"]["client_id"] = json!(Uuid::new_v4());
    assert_eq!(
        call(&a, &token, wrong_client).await.0,
        StatusCode::FORBIDDEN
    );
    let mut wrong_daemon = observe.clone();
    wrong_daemon["operation"]["daemon_id"] = json!(Uuid::new_v4());
    assert_eq!(
        call(&a, &token, wrong_daemon).await.0,
        StatusCode::FORBIDDEN
    );
    let unchanged: Value =
        sqlx::query_scalar("SELECT observation FROM memory_capture_sources WHERE id=$1")
            .bind(source)
            .fetch_one(&a.pool)
            .await
            .unwrap();
    assert_eq!(unchanged, json!(observation));
    assert_eq!(call(&a, &token, observe.clone()).await.0, StatusCode::OK);
    assert_eq!(call(&a, &token, observe.clone()).await.0, StatusCode::OK);
    let mut regressed = observe;
    regressed["operation"]["observation"]["id"] = json!(Uuid::new_v4());
    assert_eq!(call(&a, &token, regressed).await.0, StatusCode::FORBIDDEN);

    let report = Report {
        version: VERSION,
        client_id: client,
        binding_id: s.binding_id,
        generation: cmd.generation,
        client_home: cmd.home.path,
        client_account: cmd.home.account,
        checked_at: time::OffsetDateTime::now_utc().unix_timestamp(),
        overall_state: memory_protocol::memory_client::State::Healthy,
        bundle_revision: Some(crate::agent_bundle::manifest().sha256),
        policy: Some(f.clone()),
        credential_id: cmd.credential.map(|c| c.id),
        components: Default::default(),
        cleanup_complete: false,
        workspaces: vec![],
        degraded_profiles: vec![],
    };
    let ack = body(
        &s,
        &f,
        json!({"kind":"acknowledge","command_id":command,"daemon_id":daemon,"report":report}),
    );
    let mut bad_ack = ack.clone();
    bad_ack["operation"]["report"]["generation"] = json!(100);
    assert_eq!(call(&a, &token, bad_ack).await.0, StatusCode::FORBIDDEN);
    for _ in 0..2 {
        assert_eq!(call(&a, &token, ack.clone()).await.0, StatusCode::OK);
    }
    assert!(call(&a, &token, pending).await.1["body"]["delivery"].is_null());
    assert_eq!(call(&a, &token, delivery).await.0, StatusCode::NOT_FOUND);
    let revision = fleet.status(&s, &f, host).await.unwrap()["revision"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let second = fleet
        .request(&s, &f, host, Action::Refresh, revision, "refresh-fixture")
        .await
        .unwrap();
    assert_eq!(call(&a, &token, body(&s, &f, json!({"kind":"delivery_failed","command_id":second,"daemon_id":daemon,"reason":"rejected"}))).await.0, StatusCode::OK);
    assert_eq!(
        call(
            &a,
            &token,
            body(
                &s,
                &f,
                json!({"kind":"delivery","command_id":second,"daemon_id":daemon})
            )
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn integration_business_requires_independent_target_authority() {
    let (a, mut s, f, token, _) = fixture().await;
    let user: Uuid = sqlx::query_scalar("SELECT user_id FROM memory_facade_accounts WHERE id=$1")
        .bind(s.tenant_id)
        .fetch_one(&a.pool)
        .await
        .unwrap();
    let context = Uuid::new_v4();
    let operator = Uuid::new_v4();
    sqlx::query("INSERT INTO operators(id) VALUES($1)")
        .bind(operator)
        .execute(&a.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO specialist_contexts(id,user_id,operator_id,revision,kind,spec) VALUES($1,$2,$3,1,'personal',''::bytea)").bind(context).bind(user).bind(operator).execute(&a.pool).await.unwrap();
    sqlx::query("UPDATE memory_facade_bindings SET repository_id=NULL,scope_type='business_context',business_context_id=$2,upstream_project_id=$2::text WHERE id=$1")
        .bind(s.binding_id).bind(context).execute(&a.pool).await.unwrap();
    s.repository_id = None;
    s.scope_type = "business_context".into();
    s.upstream_project_id = context.to_string();
    let configuration = json!({"owner_id":user,"customer_id":null,"context_id":context,"context_revision":1,"context_grant_revision":1,
        "specialist_id":Uuid::new_v4(),"config_version_id":Uuid::new_v4(),"config_revision":1,"allowed_capabilities":[],
        "config":{"title":"fixture","instructions":"fixture","input_schema":"fixture","output_schema":"fixture","runtime":null,
        "systems":[],"skills":[],"model":null,"native_profile":null,"settings_authority":"native","memory_mode":"off","policy_revision":1,"requested_capabilities":[]}});
    let operation = json!({"kind":"enroll_business","configuration":configuration,"native_coverage":{"state":"unavailable"}});
    assert_eq!(
        call(&a, &token, body(&s, &f, operation)).await.0,
        StatusCode::FORBIDDEN
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_business_enrollments")
        .fetch_one(&a.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn integration_does_not_activate_production_or_generic_capture() {
    let (a, s, f, token, _) = fixture().await;
    let negotiation = tests::request(
        &a,
        "/api/v1/memory/ade/negotiate",
        &token,
        json!({"contract_version":ADAPTER_VERSION,"scope":s}),
    )
    .await;
    let caps: Value =
        serde_json::from_slice(&to_bytes(negotiation.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(caps["inventory_complete"], false);
    assert!(caps["controls_version"].is_null());
    let capture = tests::request(
        &a,
        "/api/v1/memory/ade/dispatch",
        &token,
        json!(Dispatch {
            contract_version: ADAPTER_VERSION.into(),
            request_id: Uuid::new_v4(),
            scope: s.clone(),
            fence: f.clone(),
            method: "POST".into(),
            path: "/capture/finalize".into(),
            query: None,
            body: json!({}),
            idempotency_key: Some("capture-fixture".into()),
            expected_revision: None,
            stream_cursor: None
        }),
    )
    .await;
    assert_eq!(capture.status(), StatusCode::SERVICE_UNAVAILABLE);
    sqlx::query("UPDATE memory_item_store_state SET fixture_only=false WHERE binding_id=$1")
        .bind(s.binding_id)
        .execute(&a.pool)
        .await
        .unwrap();
    assert_eq!(
        call(
            &a,
            &token,
            body(
                &s,
                &f,
                json!({"kind":"pending_delivery","command_id":Uuid::new_v4()})
            )
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
}
