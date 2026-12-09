//! EX-18: a repository the account has never used gets its project memory on
//! the first host request, set up from the account's global binding and model
//! defaults; nothing is created for another account or a refused credential.
use super::host_tests::{account, call, host_credential};
use super::*;
use crate::memory::providers::embeddings;
use crate::memory::runtime_authority::RuntimeAuthority;
use memory_protocol::memory::providers::{Capability, Model, Placement};
use tower::ServiceExt;

fn voyage() -> Value {
    let mut model = Model {
        provider: embeddings::OPENROUTER_VOYAGE.into(),
        model: embeddings::OPENROUTER_VOYAGE_MODEL.into(),
        model_revision: embeddings::revision(embeddings::OPENROUTER_VOYAGE)
            .unwrap()
            .into(),
        catalog_revision: embeddings::CATALOG.into(),
        parameters: [("dimensions".to_string(), json!(1024))].into(),
        capability: Capability::Embedding,
        placement: Placement::Cloud,
        endpoint: embeddings::OPENROUTER_ENDPOINT.into(),
        region: embeddings::REGION.into(),
        credential: None,
        space: None,
    };
    model.space = Some(embeddings::space::identity(&model).unwrap());
    json!({"state":"model","selection":model})
}

fn judge() -> Value {
    json!({"state":"model","selection":{"provider":"claude-subscription","model":"claude-haiku-4-5-20251001",
        "model_revision":"claude-cli.2.1.289.contract.v1","catalog_revision":"tricktic.claude-subscription.2026-10-05.v1",
        "parameters":{},"capability":"structured_generation","placement":"cloud","endpoint":"https://api.anthropic.com/v1/messages",
        "region":"provider-global","credential":null,"space":null}})
}

/// The account's global binding carries a spend policy and open model egress;
/// the account holds an embedding default and a Claude default.
async fn account_defaults(pool: &sqlx::PgPool, tenant: Uuid, global: Uuid) {
    let policy = json!({"cloud_allowed":true,"endpoints":["https://openrouter.ai/api/v1/embeddings"],"regions":["provider-global"],
        "sensitivities":["normal"],"diagnostic_body_capture":false,
        "limits":{"requests_per_hour":10,"concurrency":1,"spend_microusd_per_hour":1,"max_attempts":1,"timeout_ms":1000}});
    for scope in [tenant, global] {
        sqlx::query(
            "INSERT INTO memory_provider_policies(tenant_id,scope_id,policy) VALUES($1,$2,$3)",
        )
        .bind(tenant)
        .bind(scope)
        .bind(&policy)
        .execute(pool)
        .await
        .unwrap();
    }
    sqlx::query("INSERT INTO memory_job_egress(binding_id,model_allowed,cloud_allowed) VALUES($1,true,true)")
        .bind(global).execute(pool).await.unwrap();
    for (surface, assignment) in [("memory.embedding", voyage()), ("memory.distill", judge())] {
        sqlx::query("INSERT INTO memory_account_model_defaults(account_id,surface,revision,assignment,source_binding_id) VALUES($1,$2,1,$3,$4)")
            .bind(tenant).bind(surface).bind(assignment).bind(global).execute(pool).await.unwrap();
    }
}

async fn bindings_named(pool: &sqlx::PgPool, project: &str) -> Vec<(Uuid, Uuid)> {
    sqlx::query_as("SELECT id,account_id FROM memory_facade_bindings WHERE upstream_project_id=$1 ORDER BY account_id")
        .bind(project).fetch_all(pool).await.unwrap()
}

pub(super) async fn post(
    a: &Authority,
    path: &str,
    token: &str,
    scope: &str,
    key: &str,
    body: Value,
) -> (StatusCode, Value) {
    let response = a
        .clone()
        .router()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri(path)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-memory-scope", scope)
                .header("x-memory-contract", "ade.memory.facade.v1")
                .header("idempotency-key", key)
                .body(axum::body::Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 4 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn first_use_creates_project_from_account_defaults_and_serves_it() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let mine = account(&pool).await;
    account_defaults(&pool, mine.tenant, mine.global).await;
    sqlx::query("INSERT INTO memory_account_causal_ab_defaults(account_id,enabled,holdout_share) VALUES($1,true,0.2)")
        .bind(mine.tenant).execute(&pool).await.unwrap();
    let serving = Authority::with_context(RuntimeAuthority::serving(pool.clone()));
    let (host, token) = host_credential(&pool, mine.tenant, "current").await;
    let project = format!("fresh-{}", &Uuid::new_v4().simple().to_string()[..10]);
    let scope = format!("project:{project}");

    // A save in the unknown repository is served, not refused.
    let (status, saved) = post(
        &serving,
        "/api/memory/v1/host/write",
        &token,
        &scope,
        "first-save",
        json!({"tool":"remember","agent":"claude","arguments":{"content":"Fresh repository fact kappa.","kind":"semantic"}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    // A library path is a fact, not a key; a credential is named as such.
    let (status, saved) = post(
        &serving,
        "/api/memory/v1/host/write",
        &token,
        &scope,
        "path-save",
        json!({"tool":"remember","agent":"claude","arguments":{"content":"Query read-only with LD_LIBRARY_PATH=/opt/postgresql-16/usr/lib/x86_64-linux-gnu psql.","kind":"semantic"}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (status, refused) = post(
        &serving,
        "/api/memory/v1/host/write",
        &token,
        &scope,
        "secret-save",
        json!({"tool":"remember","agent":"claude","arguments":{"content":"Use password=synthetic-fixture.","kind":"semantic"}}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(refused["code"], "secret_prohibited");
    let created = bindings_named(&pool, &project).await;
    assert_eq!(created.len(), 1);
    let (binding, owner) = created[0];
    assert_eq!(owner, mine.tenant);
    let ab: (bool, f64) = sqlx::query_as(
        "SELECT enabled,holdout_share FROM memory_causal_ab_settings WHERE binding_id=$1",
    )
    .bind(binding)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(ab, (true, 0.2));
    let (status, view) = call(
        &serving,
        "GET",
        "/api/memory/v1/binding",
        &token,
        Some(&scope),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["scope"]["binding_id"], json!(binding));
    assert_eq!(view["scope"]["actor_kind"], "agent");
    assert_eq!(view["scope"]["upstream_project_id"], json!(project));
    // A recall there is served too.
    let (status, recalled) = post(
        &serving,
        "/api/memory/v1/mcp",
        &token,
        &scope,
        "first-recall",
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"recall","arguments":{"query":"kappa"}}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{recalled}");
    assert!(recalled["error"].is_null(), "{recalled}");

    // Store state, owner grant, policy and egress follow the global binding.
    let (mode, paused, ready): (String, bool, bool) = sqlx::query_as(
        "SELECT mode,paused,restore_ready FROM memory_item_store_state WHERE binding_id=$1",
    )
    .bind(binding)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((mode.as_str(), paused, ready), ("learn", false, true));
    let grants: Vec<(String, Vec<String>)> = sqlx::query_as("SELECT g.actor_kind,g.capabilities FROM memory_facade_grants g WHERE g.binding_id=$1 ORDER BY actor_kind DESC")
        .bind(binding).fetch_all(&pool).await.unwrap();
    let global_caps: Vec<String> = sqlx::query_scalar(
        "SELECT capabilities FROM memory_facade_grants WHERE binding_id=$1 AND actor_kind='owner'",
    )
    .bind(mine.global)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(grants.len(), 2, "{grants:?}");
    assert_eq!(grants[0], ("owner".to_string(), global_caps));
    assert_eq!(grants[1].0, "agent");
    let linked: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_host_grants WHERE host_credential_id=$1 AND binding_id=$2)")
        .bind(host).bind(binding).fetch_one(&pool).await.unwrap();
    assert!(linked);
    let policies: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_provider_policies WHERE tenant_id=$1 AND scope_id=$2",
    )
    .bind(mine.tenant)
    .bind(binding)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(policies, 1);
    let egress: (bool, bool) = sqlx::query_as(
        "SELECT model_allowed,cloud_allowed FROM memory_job_egress WHERE binding_id=$1",
    )
    .bind(binding)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(egress, (true, true));

    // Model surfaces are the account defaults; no project key is stored.
    let surfaces: Vec<(String, Value, Option<i64>, String)> = sqlx::query_as("SELECT surface,active,default_revision,active_health FROM memory_provider_assignments WHERE binding_id=$1 ORDER BY surface")
        .bind(binding).fetch_all(&pool).await.unwrap();
    assert_eq!(surfaces.len(), 2);
    assert_eq!(surfaces[0].0, "memory.distill");
    assert_eq!(surfaces[0].1, judge());
    assert_eq!(surfaces[1].1, voyage());
    assert!(surfaces.iter().all(|s| s.2 == Some(1) && s.3 == "ready"));
    let copies: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_provider_credentials WHERE tenant_id=$1")
            .bind(mine.tenant)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(copies, 0);
    // An empty project reads its embedding space from the start.
    let space: Option<Uuid> = sqlx::query_scalar("SELECT r.space_id FROM memory_embedding_reads r JOIN memory_embedding_spaces e ON e.id=r.space_id AND e.state='ready' JOIN memory_retrieval_config c ON c.binding_id=r.binding_id AND c.model_space=e.model_space AND c.provider_allowed WHERE r.binding_id=$1")
        .bind(binding).fetch_optional(&pool).await.unwrap().flatten();
    assert!(space.is_some());

    // Its identity is the one memory-provision.py derives for this project.
    let expected = std::process::Command::new("python3")
        .arg("-c")
        .arg("import json,sys,uuid; n=uuid.UUID('5b0f6b5e-8f0c-4d0e-9a51-6c1d2f3e4a70'); print(uuid.uuid5(n, json.dumps(['binding',sys.argv[1],'project',sys.argv[2]],separators=(',',':'))))")
        .arg(view["scope"]["upstream_owner_id"].as_str().unwrap())
        .arg(&project)
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&expected.stdout).trim(),
        binding.to_string()
    );
}

#[tokio::test]
async fn concurrent_first_uses_converge_on_one_project() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let mine = account(&pool).await;
    account_defaults(&pool, mine.tenant, mine.global).await;
    let serving = Authority::with_context(RuntimeAuthority::serving(pool.clone()));
    let (_, token) = host_credential(&pool, mine.tenant, "current").await;
    let (_, second) = host_credential(&pool, mine.tenant, "current").await;
    let project = format!("race-{}", &Uuid::new_v4().simple().to_string()[..10]);
    let scope = format!("project:{project}");
    let mut tasks = tokio::task::JoinSet::new();
    // Align first requests so project and per-host grant creation contend.
    let start = std::sync::Arc::new(tokio::sync::Barrier::new(8));
    for n in 0..8 {
        let start = start.clone();
        let (serving, scope) = (serving.clone(), scope.clone());
        let token = if n % 2 == 0 {
            token.clone()
        } else {
            second.clone()
        };
        tasks.spawn(async move {
            start.wait().await;
            call(
                &serving,
                "GET",
                "/api/memory/v1/binding",
                &token,
                Some(&scope),
                None,
            )
            .await
        });
    }
    let mut seen = std::collections::BTreeSet::new();
    while let Some(result) = tasks.join_next().await {
        let (status, view) = result.unwrap();
        assert_eq!(status, StatusCode::OK, "{view}");
        seen.insert(view["scope"]["binding_id"].to_string());
    }
    assert_eq!(seen.len(), 1);
    let created = bindings_named(&pool, &project).await;
    assert_eq!(created.len(), 1);
    let binding = created[0].0;
    let counts: (i64, i64, i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM memory_facade_grants WHERE binding_id=$1 AND actor_kind='owner'),(SELECT count(*) FROM memory_host_grants WHERE binding_id=$1),(SELECT count(*) FROM memory_provider_history WHERE binding_id=$1),(SELECT count(*) FROM memory_embedding_spaces WHERE binding_id=$1)")
        .bind(binding).fetch_one(&pool).await.unwrap();
    // One owner grant, one agent grant per host credential, each default
    // applied once, one embedding space.
    assert_eq!(counts, (1, 2, 2, 1));
}

#[tokio::test]
async fn automatic_creation_never_crosses_accounts_or_refused_credentials() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let mine = account(&pool).await;
    let theirs = account(&pool).await;
    let serving = Authority::with_context(RuntimeAuthority::serving(pool.clone()));
    let (_, token) = host_credential(&pool, mine.tenant, "current").await;

    // Another account's project name names a project of this account only;
    // theirs keeps its one binding and gains no grant for this host.
    let scope = format!("project:{}", theirs.project_id);
    let (status, view) = call(
        &serving,
        "GET",
        "/api/memory/v1/binding",
        &token,
        Some(&scope),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_ne!(view["scope"]["binding_id"], json!(theirs.project));
    let named = bindings_named(&pool, &theirs.project_id).await;
    assert_eq!(named.len(), 2);
    assert!(named
        .iter()
        .any(|(b, a)| *b == theirs.project && *a == theirs.tenant));
    assert!(named.iter().any(|(_, a)| *a == mine.tenant));
    let foreign: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_host_grants h JOIN memory_facade_bindings b ON b.id=h.binding_id WHERE b.account_id=$1")
        .bind(theirs.tenant).fetch_one(&pool).await.unwrap();
    assert_eq!(foreign, 0);

    // Refused credentials, malformed scopes and fixture processes create nothing.
    let unknown = |p: &str| format!("unknown-{p}-{}", &Uuid::new_v4().simple().to_string()[..8]);
    for state in ["revoked", "expired"] {
        let (_, bad) = host_credential(&pool, mine.tenant, state).await;
        let project = unknown(state);
        let (status, _) = call(
            &serving,
            "GET",
            "/api/memory/v1/binding",
            &bad,
            Some(&format!("project:{project}")),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{state}");
        assert!(bindings_named(&pool, &project).await.is_empty(), "{state}");
    }
    let project = unknown("token");
    let (status, _) = call(
        &serving,
        "GET",
        "/api/memory/v1/binding",
        "memhost_unknown",
        Some(&format!("project:{project}")),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(bindings_named(&pool, &project).await.is_empty());
    let (status, _) = call(
        &serving,
        "GET",
        "/api/memory/v1/binding",
        &token,
        Some("project:../x"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let fixture = Authority::new(pool.clone());
    let project = unknown("fixture");
    let (status, _) = call(
        &fixture,
        "GET",
        "/api/memory/v1/binding",
        &token,
        Some(&format!("project:{project}")),
        None,
    )
    .await;
    assert_ne!(status, StatusCode::OK);
    assert!(bindings_named(&pool, &project).await.is_empty());

    // A project the owner revoked is never recreated.
    let scope = format!("project:{}", mine.project_id);
    sqlx::query("UPDATE memory_facade_bindings SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(mine.project)
        .execute(&pool)
        .await
        .unwrap();
    let (status, _) = call(
        &serving,
        "GET",
        "/api/memory/v1/binding",
        &token,
        Some(&scope),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(bindings_named(&pool, &mine.project_id).await.len(), 1);

    // An account whose global memory is closed gets no new projects.
    serving::disable(&pool, theirs.global).await.unwrap();
    let (_, closed) = host_credential(&pool, theirs.tenant, "current").await;
    let project = unknown("closed");
    let (status, _) = call(
        &serving,
        "GET",
        "/api/memory/v1/binding",
        &closed,
        Some(&format!("project:{project}")),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(bindings_named(&pool, &project).await.is_empty());
}
