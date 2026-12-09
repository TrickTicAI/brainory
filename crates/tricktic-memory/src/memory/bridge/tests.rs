use super::*;
use axum::body::{to_bytes, Body};
use axum::http::Request;
use memory_protocol::memory::ActorKind;
use std::os::unix::fs::PermissionsExt;
use tower::ServiceExt;
#[path = "../../../../../apps/web/scripts/memory-facade-fixture.rs"]
mod browser_library;
mod downloads;
mod routes;
mod security;
#[path = "tests/config.rs"]
mod test_config;
mod upstream;

fn scope() -> Scope {
    Scope {
        tenant_id: Uuid::new_v4(),
        actor_id: Uuid::new_v4(),
        installation_id: Uuid::new_v4(),
        authority_id: Uuid::new_v4(),
        authority_epoch: 1,
        binding_id: Uuid::new_v4(),
        binding_revision: 1,
        repository_id: Some(Uuid::new_v4()),
        scope_type: "project".into(),
        upstream_owner_id: "synthetic-owner".into(),
        upstream_project_id: "synthetic-project".into(),
        actor_kind: ActorKind::Owner,
        grant_revision: 1,
        capabilities: vec![
            "memory.inspect".into(),
            "memory.manage_content".into(),
            "memory.manage_policy".into(),
            "memory.manage_cases".into(),
            "memory.export".into(),
            "recall".into(),
            "remember".into(),
            "memory.execute_promotion".into(),
        ],
        sensitivities: vec!["normal".into()],
        read_only: false,
    }
}
fn fence() -> Fence {
    Fence {
        policy_epochs: vec![1, 1, 1],
        permission_revision: 1,
        deletion_watermark: 0,
        mode: Mode::Learn,
        paused: false,
    }
}

#[test]
fn registry_covers_every_approved_source_method_exactly_once() {
    let manifest: Value = serde_json::from_str(include_str!(
        "../../../../../docs/specs/ade-memory-routes.json"
    ))
    .unwrap();
    let source = manifest["routes"].as_array().unwrap();
    for row in source {
        assert_eq!(
            catalog::registry()
                .iter()
                .filter(|r| r.source == row["path"].as_str().unwrap()
                    && r.method == row["method"].as_str().unwrap())
                .count(),
            1
        );
    }
    assert_eq!(
        catalog::registry().iter().filter(|r| !r.extension).count(),
        106
    );
    let unique: std::collections::HashSet<_> = catalog::registry()
        .iter()
        .map(|r| (&r.method, &r.path))
        .collect();
    assert_eq!(unique.len(), catalog::registry().len());
    assert!(catalog::registry().iter().all(|r| r
        .actual_source(&r.path.replace("{item_id}", "id"))
        .is_some()
        || r.path.contains('{')));
}
#[test]
fn read_only_grants_and_owner_capabilities_cannot_be_upgraded_by_discovery() {
    let mut s = scope();
    s.actor_kind = ActorKind::Agent;
    s.read_only = true;
    let route = catalog::registry()
        .iter()
        .find(|r| r.path == "/mcp" && r.method == "POST")
        .unwrap();
    for tool in [
        "remember",
        "correct",
        "forget",
        "memory.mark_useful",
        "memory.request_promotion",
        "memory.execute_promotion",
        "memory.promotion_status",
    ] {
        assert!(catalog::authorize(
            route,
            &s,
            &json!({"jsonrpc":"2.0","method":"tools/call","params":{"name":tool}}),
            Some(&fence())
        )
        .is_err());
    }
    let recall = json!({"jsonrpc":"2.0","method":"tools/call","params":{"name":"recall"}});
    assert!(catalog::authorize(route, &s, &recall, Some(&fence())).is_ok());
    let mut off = fence();
    off.mode = Mode::Off;
    assert_eq!(
        catalog::authorize(route, &s, &recall, Some(&off))
            .unwrap_err()
            .code,
        "policy_denied"
    );
    let owner = catalog::registry()
        .iter()
        .find(|r| r.path == "/items" && r.method == "GET")
        .unwrap();
    assert!(catalog::authorize(owner, &s, &Value::Null, Some(&fence())).is_err());
    s.actor_kind = ActorKind::Owner;
    assert!(catalog::authorize(owner, &s, &Value::Null, Some(&off)).is_ok());
    for value in [
        json!({"tenant_id":Uuid::new_v4()}),
        json!({"params":{"arguments":{"project_id":"foreign"}}}),
        json!({"sensitivities":["secret"]}),
        json!({"actor_kind":"owner"}),
    ] {
        assert!(catalog::selectors(&s, &value).is_err());
    }
}
#[test]
fn credential_files_require_private_regular_owned_files() {
    use std::os::unix::fs::symlink;
    let root = std::env::temp_dir().join(format!("memory-credentials-{}", Uuid::new_v4()));
    std::fs::create_dir(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let id = Uuid::new_v4();
    let path = root.join(id.to_string());
    assert!(credentials::load(&root, id).is_err());
    std::fs::write(&path, "synthetic-scoped-authority-credential").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(credentials::load(&root, id).is_ok());
    let linked = Uuid::new_v4();
    symlink(&path, root.join(linked.to_string())).unwrap();
    assert!(credentials::load(&root, linked).is_err());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(credentials::load(&root, id).is_err());
    std::fs::remove_dir_all(root).unwrap();
}

struct Fixture {
    bridge: Bridge,
    token: String,
    binding: BindingView,
    root: PathBuf,
    grant: Uuid,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
async fn fixture(pool: &crate::db::PgPool, base: &str) -> Fixture {
    let user: Uuid = sqlx::query_scalar(
        "INSERT INTO users(display_name) VALUES('synthetic memory facade') RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let actor:Uuid=sqlx::query_scalar("INSERT INTO android_clients(user_id,name) VALUES($1,'synthetic memory client') RETURNING id").bind(user).fetch_one(pool).await.unwrap();
    let token = format!("synthetic-memory-owner-{}", Uuid::new_v4());
    let generation:i64=sqlx::query_scalar("INSERT INTO client_access_tokens(client_id,token_hash,expires_at) VALUES($1,$2,now()+interval '1 hour') RETURNING security_generation").bind(actor).bind(crate::auth::hash_secret(&token)).fetch_one(pool).await.unwrap();
    let mut scope = scope();
    scope.actor_id = actor;
    let credential = Uuid::new_v4();
    let grant = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_facade_authorities(id,installation_id,base_url,epoch) VALUES($1,$2,$3,1)").bind(scope.authority_id).bind(scope.installation_id).bind(base).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES($1,$2,$3,$4)").bind(scope.tenant_id).bind(user).bind(scope.authority_id).bind(&scope.upstream_owner_id).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,upstream_project_id,scope_type) VALUES($1,$2,$3,$4,'project')").bind(scope.binding_id).bind(scope.tenant_id).bind(scope.repository_id).bind(&scope.upstream_project_id).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,security_generation,expires_at) VALUES($1,$2,$3,'owner',$4,$5,$6,false,$7,now()+interval '1 hour')").bind(grant).bind(scope.binding_id).bind(actor).bind(credential).bind(&scope.capabilities).bind(&scope.sensitivities).bind(generation).execute(pool).await.unwrap();
    let root = std::env::temp_dir().join(format!("rs-memory-fixture-{}", Uuid::new_v4()));
    std::fs::create_dir(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = root.join(credential.to_string());
    std::fs::write(&path, "synthetic-scoped-authority-credential").unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    Fixture {
        bridge: Bridge {
            app: AppState::new(
                test_config::test_config(crate::config::ServerEnv::Tailnet, false),
                pool.clone(),
            ),
            credentials: root.clone(),
            timeout: Duration::from_secs(3),
        },
        token,
        binding: BindingView {
            scope,
            expires_at: 0,
        },
        root,
        grant,
    }
}
async fn call(
    f: &Fixture,
    method: &str,
    path: &str,
    body: Value,
    extras: &[(&str, &str)],
) -> (StatusCode, Value, HeaderMap) {
    let app = router(f.bridge.clone());
    let mut builder = Request::builder()
        .method(method)
        .uri(format!("/api/memory/v1{path}"))
        .header("authorization", format!("Bearer {}", f.token))
        .header("content-type", "application/json")
        .header("cookie", "synthetic-browser-cookie=never-forward")
        .header("x-memory-binding", f.binding.scope.binding_id.to_string());
    for (k, v) in extras {
        builder = builder.header(*k, *v);
    }
    let mut request = builder.body(Body::from(body.to_string())).unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo("127.0.0.1:4567".parse::<SocketAddr>().unwrap()));
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), transport::MAX_REPLY)
        .await
        .unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("synthetic-scoped-authority-credential"));
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        headers,
    )
}
fn mutation_headers() -> Vec<(&'static str, &'static str)> {
    vec![
        ("x-memory-contract", FACADE_VERSION),
        ("x-memory-policy-epochs", "[1,1,1]"),
        ("idempotency-key", "synthetic-write-1"),
        ("if-match", "\"1\""),
    ]
}
