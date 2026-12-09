use super::*;
use crate::memory::clients::tests::bootstrap::{setup, Setup};
use axum::body::{to_bytes, Body};
use memory_protocol::{
    memory::integration as wire,
    memory_client::{Command, Report, State as ClientState},
};
use tower::ServiceExt;

async fn value(response: Response) -> Value {
    assert_eq!(response.status(), StatusCode::OK);
    serde_json::from_slice(
        &to_bytes(response.into_body(), 2 * 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap()
}
async fn integrate(a: &Authority, f: &Setup, operation: wire::Operation) -> Response {
    tests::request(
        a,
        "/api/v1/memory/ade/integration",
        &f.token,
        json!(wire::Request {
            contract_version: wire::VERSION.into(),
            request_id: Uuid::new_v4(),
            scope: f.scope.clone(),
            fence: f.fence.clone(),
            operation,
        }),
    )
    .await
}
async fn get(a: &Authority, path: &str, token: &str) -> Response {
    a.clone()
        .router()
        .oneshot(
            axum::http::Request::builder()
                .uri(path)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}
fn request(f: &Setup, path: String, method: &str) -> Dispatch {
    Dispatch {
        contract_version: ADAPTER_VERSION.into(),
        request_id: Uuid::new_v4(),
        scope: f.scope.clone(),
        fence: f.fence.clone(),
        method: method.into(),
        path,
        query: None,
        body: Value::Null,
        idempotency_key: Some("synthetic-http-setup".into()),
        expected_revision: Some("1".into()),
        stream_cursor: None,
    }
}

#[tokio::test]
async fn closed_http_enrollment_delivery_metadata_and_ack_never_open_memory() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = setup(false).await;
    let a = Authority::with_context(f.context());
    let caps = value(
        tests::request(
            &a,
            "/api/v1/memory/ade/negotiate",
            &f.token,
            json!(Negotiation {
                contract_version: ADAPTER_VERSION.into(),
                scope: f.scope.clone()
            }),
        )
        .await,
    )
    .await;
    assert!(caps["controls_version"].is_null());
    assert_eq!(caps["inventory_complete"], false);
    assert_eq!(caps["fence"]["mode"], "off");
    let bundle = value(get(&a, "/api/v1/memory/client-bundles/current", &f.token).await).await;
    assert_eq!(bundle["sha256"], crate::agent_bundle::manifest().sha256);
    for _ in 0..2 {
        let reply = value(
            integrate(
                &a,
                &f,
                wire::Operation::Enroll {
                    host_id: f.host,
                    daemon_id: f.daemon,
                    home: memory_protocol::memory_client::Home {
                        account: "fixture".into(),
                        path: "/synthetic/owner".into(),
                        uid: 1234,
                    },
                    authority_origin: f.manifest.identity.origin.clone(),
                },
            )
            .await,
        )
        .await;
        assert_eq!(reply["body"]["client_id"], json!(f.client));
    }
    value(
        integrate(
            &a,
            &f,
            wire::Operation::Connection {
                host_id: f.host,
                daemon_id: f.daemon,
                online: true,
            },
        )
        .await,
    )
    .await;
    let r = request(
        &f,
        format!("/api/v1/hosts/{}/memory-client/install", f.host),
        "POST",
    );
    let first =
        value(tests::request(&a, "/api/v1/memory/ade/dispatch", &f.token, json!(r)).await).await;
    assert_eq!(first["status"], 200);
    let command_id: Uuid = serde_json::from_value(first["receipt_id"].clone()).unwrap();
    let second =
        value(tests::request(&a, "/api/v1/memory/ade/dispatch", &f.token, json!(r)).await).await;
    assert_eq!(first["receipt_id"], second["receipt_id"]);
    assert!(!first.to_string().contains("rsm_"));
    let pending =
        value(integrate(&a, &f, wire::Operation::PendingDelivery { command_id }).await).await;
    assert_eq!(pending["body"]["delivery"]["daemon_id"], json!(f.daemon));
    let delivered = value(
        integrate(
            &a,
            &f,
            wire::Operation::Delivery {
                command_id,
                daemon_id: f.daemon,
            },
        )
        .await,
    )
    .await;
    let command: Command = serde_json::from_value(delivered["body"].clone()).unwrap();
    let credential = command.credential.as_ref().unwrap();
    assert!(credential.token.starts_with("rsm_"));
    let metadata = value(
        get(
            &a,
            "/api/memory/v1/controls/capabilities",
            &credential.token,
        )
        .await,
    )
    .await;
    assert_eq!(metadata["scope"]["actor_kind"], "agent");
    assert_eq!(metadata["fence"], json!(f.fence));
    assert_eq!(metadata["inventory_complete"], false);
    assert_eq!(
        get(
            &a,
            "/api/v1/memory/client-bundles/current",
            &credential.token
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        get(&a, "/api/memory/v1/controls/capabilities", &f.token)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let report = Report {
        version: 1,
        client_id: f.client,
        binding_id: f.scope.binding_id,
        generation: command.generation,
        client_home: command.home.path.clone(),
        client_account: command.home.account.clone(),
        checked_at: time::OffsetDateTime::now_utc().unix_timestamp(),
        overall_state: ClientState::Healthy,
        bundle_revision: Some(crate::agent_bundle::manifest().sha256),
        policy: Some(command.fence.clone()),
        credential_id: Some(credential.id),
        components: Default::default(),
        cleanup_complete: false,
        workspaces: vec![],
        degraded_profiles: vec![],
    };
    value(
        integrate(
            &a,
            &f,
            wire::Operation::Acknowledge {
                command_id,
                daemon_id: f.daemon,
                report,
            },
        )
        .await,
    )
    .await;
    for path in ["/api/memory/v1/capture/boundary", "/api/memory/v1/mcp"] {
        let result = tests::request(&a, path, &credential.token, json!({})).await;
        assert_eq!(result.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
    let denied = request(&f, "/api/v1/memory/memories".into(), "GET");
    assert_eq!(
        tests::request(&a, "/api/v1/memory/ade/dispatch", &f.token, json!(denied))
            .await
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    let closed:bool=sqlx::query_scalar("SELECT NOT fixture_only AND NOT restore_ready AND mode='off' AND paused FROM memory_item_store_state WHERE binding_id=$1")
        .bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
    assert!(closed);
}

#[tokio::test]
async fn closed_http_requires_exact_service_credential_scope_fence_and_closed_phase() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = setup(false).await;
    let a = Authority::with_context(f.context());
    let other = "synthetic-unlisted-ade-credential";
    sqlx::query("INSERT INTO memory_service_credentials(id,grant_id,token_hash,expires_at) VALUES($1,$2,$3,clock_timestamp()+interval '1 hour')")
        .bind(Uuid::new_v4()).bind(f.service.grant_id).bind(crate::auth::hash_secret(other)).execute(&f.pool).await.unwrap();
    assert_eq!(
        get(&a, "/api/v1/memory/client-bundles/current", other)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let mut r = request(
        &f,
        format!("/api/v1/hosts/{}/memory-client/install", f.host),
        "POST",
    );
    r.fence.permission_revision += 1;
    assert_eq!(
        tests::request(&a, "/api/v1/memory/ade/dispatch", &f.token, json!(r))
            .await
            .status(),
        StatusCode::CONFLICT
    );
    r.fence = f.fence.clone();
    r.scope.actor_id = Uuid::new_v4();
    assert_eq!(
        tests::request(&a, "/api/v1/memory/ade/dispatch", &f.token, json!(r))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    sqlx::query("UPDATE memory_item_store_state SET restore_ready=true WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        get(&a, "/api/v1/memory/client-bundles/current", &f.token)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn read_only_service_metadata_does_not_advertise_writable_setup_or_deliver_agent_keys() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let mut f = setup(true).await;
    sqlx::query("UPDATE memory_facade_grants SET read_only=true,revision=revision+1 WHERE id=$1")
        .bind(f.service.grant_id)
        .execute(&f.pool)
        .await
        .unwrap();
    f.scope.read_only = true;
    f.scope.grant_revision += 1;
    let a = Authority::with_context(f.context());
    let caps = value(
        tests::request(
            &a,
            "/api/v1/memory/ade/negotiate",
            &f.token,
            json!(Negotiation {
                contract_version: ADAPTER_VERSION.into(),
                scope: f.scope.clone()
            }),
        )
        .await,
    )
    .await;
    assert_eq!(caps["operations"], json!([]));
    value(get(&a, "/api/v1/memory/client-bundles/current", &f.token).await).await;
    let r = request(
        &f,
        format!("/api/v1/hosts/{}/memory-client/install", f.host),
        "POST",
    );
    assert_eq!(
        tests::request(&a, "/api/v1/memory/ade/dispatch", &f.token, json!(r))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert!(f
        .fleet
        .prepare_host(&f.scope, &f.fence, f.service, f.host)
        .await
        .is_err());
}

fn workspace(f: &Setup) -> Value {
    json!({
        "root":"/synthetic/owner/repo","file_id":"1:2",
        "provider_session_id":"synthetic-http-session",
        "transcript_roots":["/synthetic/owner/transcripts"],
        "source":{
            "session_id":Uuid::new_v4(),"agent":"codex","client_version":1,
            "run_id":null,"incarnation":Uuid::new_v4(),"lineage":Uuid::new_v4(),
            "excluded":false,"internal":false,
            "observation":{
                "id":Uuid::new_v4(),"repository_id":f.scope.repository_id.unwrap(),
                "workspace_id":Uuid::new_v4(),"host_id":f.host,
                "commit_oid":"a".repeat(40),"branch_ref":null,"dirty":false,"source_sequence":0
            }
        }
    })
}
fn bind(f: &Setup, workspace: &Value) -> wire::Operation {
    wire::Operation::BindWorkspace {
        client_id: f.client,
        daemon_id: f.daemon,
        workspace: serde_json::from_value(workspace.clone()).unwrap(),
    }
}
async fn install(a: &Authority, f: &Setup) -> Command {
    let r = request(
        f,
        format!("/api/v1/hosts/{}/memory-client/install", f.host),
        "POST",
    );
    let reply =
        value(tests::request(a, "/api/v1/memory/ade/dispatch", &f.token, json!(r)).await).await;
    assert_eq!(reply["status"], 200);
    let command_id = serde_json::from_value(reply["receipt_id"].clone()).unwrap();
    let delivered = value(
        integrate(
            a,
            f,
            wire::Operation::Delivery {
                command_id,
                daemon_id: f.daemon,
            },
        )
        .await,
    )
    .await;
    serde_json::from_value(delivered["body"].clone()).unwrap()
}
async fn workspace_rows(f: &Setup) -> Vec<Value> {
    let mut values = Vec::new();
    for table in [
        "memory_capture_sources",
        "memory_clients",
        "memory_item_store_state",
    ] {
        let sql=format!("SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text),'[]'::jsonb) FROM {table} r");
        values.push(sqlx::query_scalar(&sql).fetch_one(&f.pool).await.unwrap());
    }
    values
}

#[tokio::test]
async fn closed_http_workspace_retry_observe_negotiate_rebind_and_repair_keep_exact_fence() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let mut f = setup(true).await;
    let a = Authority::with_context(f.context());
    let installed = install(&a, &f).await;
    let credential = installed.credential.unwrap();
    let mut w = workspace(&f);
    let request_id = Uuid::new_v4();
    let r = wire::Request {
        contract_version: wire::VERSION.into(),
        request_id,
        scope: f.scope.clone(),
        fence: f.fence.clone(),
        operation: bind(&f, &w),
    };
    // Discard the first response as if transport lost it after commit; replay
    // the same request and attested UUIDs without creating a second source/map.
    let first = tests::request(&a, "/api/v1/memory/ade/integration", &f.token, json!(r)).await;
    assert_eq!(first.status(), StatusCode::OK);
    drop(first);
    let before_retry = workspace_rows(&f).await;
    let reply =
        value(tests::request(&a, "/api/v1/memory/ade/integration", &f.token, json!(r)).await).await;
    assert_eq!(reply["request_id"], json!(request_id));
    assert_eq!(reply["fence"], json!(f.fence));
    assert_eq!(workspace_rows(&f).await, before_retry);
    let source_id: Uuid = serde_json::from_value(reply["body"]["source_id"].clone()).unwrap();
    let owner: Uuid = sqlx::query_scalar("SELECT actor_id FROM memory_capture_sources WHERE id=$1")
        .bind(source_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    let actual_agent: Uuid =
        sqlx::query_scalar("SELECT actor_id FROM memory_facade_grants WHERE id=$1")
            .bind(credential.id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(owner, actual_agent);
    assert_ne!(owner, f.scope.actor_id);
    let snapshot: i64 = sqlx::query_scalar(
        "SELECT snapshot_revision FROM memory_item_store_state WHERE binding_id=$1",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    w["source"]["observation"]["id"] = json!(Uuid::new_v4());
    w["source"]["observation"]["source_sequence"] = json!(1);
    w["source"]["observation"]["dirty"] = json!(true);
    let observation: wire::Observation =
        serde_json::from_value(w["source"]["observation"].clone()).unwrap();
    let reply = value(
        integrate(
            &a,
            &f,
            wire::Operation::ObserveAttested {
                client_id: f.client,
                daemon_id: f.daemon,
                source_id,
                observation: observation.clone(),
            },
        )
        .await,
    )
    .await;
    assert_eq!(reply["fence"], json!(f.fence));
    assert_eq!(reply["body"]["recorded"], true);
    let advanced: i64 = sqlx::query_scalar(
        "SELECT snapshot_revision FROM memory_item_store_state WHERE binding_id=$1",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert!(advanced > snapshot);
    let caps = value(
        tests::request(
            &a,
            "/api/v1/memory/ade/negotiate",
            &f.token,
            json!(Negotiation {
                contract_version: ADAPTER_VERSION.into(),
                scope: f.scope.clone()
            }),
        )
        .await,
    )
    .await;
    let fresh: Fence = serde_json::from_value(caps["fence"].clone()).unwrap();
    // Snapshot advancement is deliberately not confused with a policy change.
    assert_eq!(fresh, f.fence);
    f.fence = fresh;
    let rebind = value(integrate(&a, &f, bind(&f, &w)).await).await;
    assert_eq!(rebind["body"]["source_id"], json!(source_id));
    let revision: i64 = sqlx::query_scalar("SELECT revision FROM memory_clients WHERE id=$1")
        .bind(f.client)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    let mut repair = request(
        &f,
        format!("/api/v1/hosts/{}/memory-client/repair", f.host),
        "POST",
    );
    repair.expected_revision = Some(revision.to_string());
    repair.idempotency_key = Some("workspace-http-repair".into());
    let reply =
        value(tests::request(&a, "/api/v1/memory/ade/dispatch", &f.token, json!(repair)).await)
            .await;
    assert_eq!(reply["status"], 200);
    let command_id = serde_json::from_value(reply["receipt_id"].clone()).unwrap();
    let delivered = value(
        integrate(
            &a,
            &f,
            wire::Operation::Delivery {
                command_id,
                daemon_id: f.daemon,
            },
        )
        .await,
    )
    .await;
    let command: Command = serde_json::from_value(delivered["body"].clone()).unwrap();
    assert_eq!(
        command.workspaces["/synthetic/owner/repo"].observation_id,
        observation.id
    );
    assert_eq!(
        command.workspaces["/synthetic/owner/repo"].source_id,
        source_id
    );
    assert_eq!(
        tests::request(
            &a,
            "/api/memory/v1/capture/boundary",
            &credential.token,
            json!({})
        )
        .await
        .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    // A genuinely different policy Fence is still rejected before metadata work.
    let mut stale = r;
    stale.fence.permission_revision += 1;
    assert_eq!(
        tests::request(&a, "/api/v1/memory/ade/integration", &f.token, json!(stale))
            .await
            .status(),
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn closed_http_workspace_failures_preserve_source_and_map_atomically() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = setup(true).await;
    let a = Authority::with_context(f.context());
    install(&a, &f).await;
    let w = workspace(&f);
    let before = workspace_rows(&f).await;
    let mut wrong = bind(&f, &w);
    if let wire::Operation::BindWorkspace { daemon_id, .. } = &mut wrong {
        *daemon_id = Uuid::new_v4();
    }
    assert_eq!(
        integrate(&a, &f, wrong).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(workspace_rows(&f).await, before);
    sqlx::query("CREATE FUNCTION fixture_reject_http_workspace_map() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'synthetic map rejection'; END $$").execute(&f.pool).await.unwrap();
    sqlx::query("CREATE TRIGGER fixture_reject_http_workspace_map BEFORE UPDATE OF workspaces ON memory_clients FOR EACH ROW EXECUTE FUNCTION fixture_reject_http_workspace_map()").execute(&f.pool).await.unwrap();
    let failed = integrate(&a, &f, bind(&f, &w)).await;
    assert_eq!(failed.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let failure: Value =
        serde_json::from_slice(&to_bytes(failed.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(failure["code"], "internal");
    assert_eq!(failure["retryable"], true);
    assert!(!failure.to_string().contains("synthetic map rejection"));
    assert_eq!(workspace_rows(&f).await, before);
    sqlx::query("DROP FUNCTION fixture_reject_http_workspace_map() CASCADE")
        .execute(&f.pool)
        .await
        .unwrap();
    let bound = value(integrate(&a, &f, bind(&f, &w)).await).await;
    let source_id = serde_json::from_value(bound["body"]["source_id"].clone()).unwrap();
    let before = workspace_rows(&f).await;
    assert_eq!(
        integrate(
            &a,
            &f,
            wire::Operation::ObserveAttested {
                client_id: f.client,
                daemon_id: Uuid::new_v4(),
                source_id,
                observation: serde_json::from_value(w["source"]["observation"].clone()).unwrap()
            }
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(workspace_rows(&f).await, before);
}

#[tokio::test]
async fn closed_http_read_only_installed_agent_cannot_prepare_remembered_sources() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = setup(true).await;
    let a = Authority::with_context(f.context());
    let credential = install(&a, &f).await.credential.unwrap();
    let w = workspace(&f);
    let bound = value(integrate(&a, &f, bind(&f, &w)).await).await;
    let source_id = serde_json::from_value(bound["body"]["source_id"].clone()).unwrap();
    sqlx::query("UPDATE memory_facade_grants SET read_only=true,revision=revision+1 WHERE id=$1")
        .bind(credential.id)
        .execute(&f.pool)
        .await
        .unwrap();
    let before = workspace_rows(&f).await;
    assert_eq!(
        integrate(&a, &f, bind(&f, &w)).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        integrate(
            &a,
            &f,
            wire::Operation::ObserveAttested {
                client_id: f.client,
                daemon_id: f.daemon,
                source_id,
                observation: serde_json::from_value(w["source"]["observation"].clone()).unwrap()
            }
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(workspace_rows(&f).await, before);
}
