//! EX-07/08: the pinned, unmodified Metrix memory client against a disposable
//! serving process, for a global and a project binding of one account, and the
//! front-door learning work through the worker's real model composition.
use super::*;
use crate::memory::runtime_authority::RuntimeAuthority;
use tower::ServiceExt;

const OWNER_CAPABILITIES: &[&str] = &[
    "recall",
    "remember",
    "correct",
    "forget",
    "mcp",
    "memory.inspect",
    "memory.manage_content",
    "memory.manage_models",
    "memory.mark_useful",
];

pub(super) struct Account {
    pub(super) tenant: Uuid,
    pub(super) global: Uuid,
    pub(super) project: Uuid,
    pub(super) project_id: String,
}

/// One provisioned account: a global and a project binding, each with an
/// owner grant, enabled by the operator the way `memory-service enable-binding`
/// does. Unique ids keep the shared disposable database collision free.
pub(super) async fn account(pool: &sqlx::PgPool) -> Account {
    let owner = format!("owner-{}", Uuid::new_v4());
    let project_id = format!("repo-{}", &Uuid::new_v4().simple().to_string()[..12]);
    let user: Uuid = sqlx::query_scalar(
        "INSERT INTO users(display_name) VALUES('synthetic compat owner') RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let (authority, tenant) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO memory_facade_authorities(id,installation_id,base_url,epoch) VALUES($1,$2,'http://127.0.0.1:1',1)").bind(authority).bind(Uuid::new_v4()).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES($1,$2,$3,$4)").bind(tenant).bind(user).bind(authority).bind(&owner).execute(pool).await.unwrap();
    let caps: Vec<String> = OWNER_CAPABILITIES.iter().map(|c| c.to_string()).collect();
    let mut ids = vec![];
    for (kind, upstream, repository) in [
        ("global_user", owner.clone(), None),
        ("project", project_id.clone(), Some(Uuid::new_v4())),
    ] {
        let binding = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,$4,$5)").bind(binding).bind(tenant).bind(repository).bind(kind).bind(&upstream).execute(pool).await.unwrap();
        sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode,paused) VALUES($1,false,ARRAY[1,1,1],1,false,'off',true)").bind(binding).execute(pool).await.unwrap();
        let grant = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$1,$4,ARRAY['normal','internal','sensitive'],false,now()+interval '1 hour')").bind(grant).bind(binding).bind(Uuid::new_v4()).bind(&caps).execute(pool).await.unwrap();
        serving::enable(pool, binding, false).await.unwrap();
        ids.push(binding);
    }
    Account {
        tenant,
        global: ids[0],
        project: ids[1],
        project_id,
    }
}

async fn credential(pool: &sqlx::PgPool, tenant: Uuid, state: &str) -> String {
    let token = format!("memagent_{}", Uuid::new_v4().simple());
    let (expires, revoked) = match state {
        "expired" => ("clock_timestamp()-interval '1 second'", "NULL"),
        "revoked" => ("clock_timestamp()+interval '1 hour'", "clock_timestamp()"),
        _ => ("clock_timestamp()+interval '1 hour'", "NULL"),
    };
    sqlx::query(&format!("INSERT INTO memory_compat_credentials(id,account_id,token_hash,expires_at,revoked_at) VALUES($1,$2,$3,{expires},{revoked})"))
        .bind(Uuid::new_v4()).bind(tenant).bind(crate::auth::hash_secret(&token)).execute(pool).await.unwrap();
    token
}

async fn call(
    a: &Authority,
    method: &str,
    path: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let response = a
        .clone()
        .router()
        .oneshot(
            axum::http::Request::builder()
                .method(method)
                .uri(path)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(match body {
                    Some(b) => axum::body::Body::from(b.to_string()),
                    None => axum::body::Body::empty(),
                })
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn driver(
    phase: &str,
    url: &str,
    token: &str,
    home: &std::path::Path,
    repo: &std::path::Path,
    project: &str,
) -> Value {
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/metrix-client-driver/driver.py");
    let out = std::process::Command::new("python3")
        .arg(script)
        .args([phase, repo.to_str().unwrap(), project])
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("METRIX_API_URL", url)
        .env("METRIX_MEMORY_TOKEN", token)
        .env("METRIX_OWNER_ENV_FILE", home.join("absent.env"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "driver {phase}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|_| panic!("driver output: {}", String::from_utf8_lossy(&out.stdout)))
}

async fn count(pool: &sqlx::PgPool, sql: &str, binding: Uuid) -> i64 {
    sqlx::query_scalar(sql)
        .bind(binding)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn pinned_metrix_client_commands_work_through_the_front_door() {
    // A neighboring learning test dispatches the whole database's queue. Keep
    // these real client proposals outside that worker's database and lifetime.
    let (pool, _scratch) = crate::db::scratch::ScratchDatabase::migrated("compatclient").await;
    let mine = account(&pool).await;
    let serving = Authority::with_context(RuntimeAuthority::serving(pool.clone()));
    let token = credential(&pool, mine.tenant, "current").await;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = serving.clone().router();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    // No dashes in the home path keeps Claude's project slug decodable.
    let home = std::env::temp_dir().join(format!("mem08home{}", Uuid::new_v4().simple()));
    let repo = home.join("work").join(&mine.project_id);
    std::fs::create_dir_all(&repo).unwrap();
    for args in [
        vec!["init", "-q"],
        vec![
            "remote",
            "add",
            "origin",
            &format!("https://example.invalid/owner/{}.git", mine.project_id),
        ],
    ] {
        assert!(std::process::Command::new("git")
            .args(&args)
            .current_dir(&repo)
            .env("HOME", &home)
            .status()
            .unwrap()
            .success());
    }

    let (u, t, h, r, p) = (
        url.clone(),
        token.clone(),
        home.clone(),
        repo.clone(),
        mine.project_id.clone(),
    );
    let written = tokio::task::spawn_blocking(move || driver("write", &u, &t, &h, &r, &p))
        .await
        .unwrap();
    let text = |v: &Value| v.to_string();
    assert_eq!(written["detected_project"], json!(mine.project_id));
    assert_eq!(written["health"]["status"], "ok");
    assert!(
        written["login"].as_str().unwrap().contains("HTTP 404"),
        "{written}"
    );
    // `metrix-mem remember` proposes; `--promote` is the owner's approval.
    for key in ["remember_global", "remember_project", "remember_rejected"] {
        assert!(written[key]["candidate_id"].is_string(), "{written}");
        assert_eq!(written[key]["promoted"], false, "{key}: {written}");
    }
    assert_eq!(written["remember_promoted"]["promoted"], true, "{written}");
    assert!(written["remember_promoted"]["item_id"].is_string());
    let tools: Vec<&str> = written["mcp_list"]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(tools, ["recall", "remember", "context_pack"], "{written}");
    // MCP remember passes the write-time gate; a risky one goes to the judge.
    let mcp = &written["mcp_remember"]["result"]["structuredContent"];
    assert_eq!(mcp["status"], "accepted", "{written}");
    assert!(mcp["memory_item_id"].is_string(), "{written}");
    let risky = &written["mcp_risky"]["result"]["structuredContent"];
    assert_eq!(risky["status"], "candidate", "{written}");
    assert_eq!(risky["review_required"], true);
    assert!(written["handoff"]["handoff"]["id"].is_string(), "{written}");
    assert_eq!(
        written["handoff_replay"]["handoff"]["id"],
        written["handoff"]["handoff"]["id"]
    );
    assert_eq!(written["handoff_replay"]["handoff"]["replayed"], true);
    assert_eq!(
        written["handoff_checkpoint"]["handoff"]["phase"],
        "checkpoint"
    );
    assert!(
        written["handoff_global"]["handoff"]["id"].is_string(),
        "{written}"
    );
    // Candidate review across both bindings.
    let pending: Vec<&str> = written["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["id"].as_str())
        .collect();
    for key in ["remember_global", "remember_project", "remember_rejected"] {
        assert!(
            pending.contains(&written[key]["candidate_id"].as_str().unwrap()),
            "{key}: {written}"
        );
    }
    assert!(pending.contains(&risky["candidate_id"].as_str().unwrap()));
    assert!(!pending.contains(
        &written["remember_promoted"]["candidate_id"]
            .as_str()
            .unwrap()
    ));
    assert_eq!(written["cli_candidates"]["code"], 0, "{written}");
    assert!(text(&written["cli_candidates"]).contains("Compat global fact"));
    assert!(
        written["promote_global"]["item_id"].is_string(),
        "{written}"
    );
    assert_eq!(written["promote_global"]["status"], "active");
    assert_eq!(
        written["promote_again"]["item_id"],
        written["promote_global"]["item_id"]
    );
    assert_eq!(written["cli_promote"]["code"], 0, "{written}");
    assert!(text(&written["cli_promote"]).contains("Promoted -> mem_"));
    assert!(written["reject"].is_null(), "{written}");
    assert!(
        written["reject_again"]
            .as_str()
            .unwrap()
            .contains("HTTP 409"),
        "{written}"
    );
    assert_eq!(
        written["rejected"][0]["id"],
        written["remember_rejected"]["candidate_id"]
    );
    assert!(
        written["deferred"].as_str().unwrap().contains("HTTP 501"),
        "{written}"
    );

    // Front-door writes are agent proposals: no new memory is owner truth.
    for binding in [mine.global, mine.project] {
        let owner_items = count(&pool, "SELECT count(*) FROM memory_item_versions WHERE binding_id=$1 AND payload->>'trust_tier'='owner'", binding).await;
        assert_eq!(owner_items, 0);
        let agent_items = count(&pool, "SELECT count(*) FROM memory_item_versions WHERE binding_id=$1 AND is_latest AND payload->>'trust_tier'='derived_trusted' AND payload->>'source_authority'='agent'", binding).await;
        assert!(agent_items >= 1);
    }
    // Capture landed as native episodic evidence on each selected binding,
    // and every finished session (not the checkpoint) waits for extraction.
    let handoffs = "SELECT count(*) FROM memory_capture_handoffs h JOIN memory_capture_sources s ON s.id=h.source_id WHERE s.binding_id=$1 AND h.payload IS NOT NULL";
    assert_eq!(count(&pool, handoffs, mine.project).await, 2);
    assert_eq!(count(&pool, handoffs, mine.global).await, 1);
    let queued = "SELECT count(*) FROM memory_learning_queue WHERE binding_id=$1 AND kind='memory.consolidate' AND state='pending'";
    assert_eq!(count(&pool, queued, mine.project).await, 1);
    assert_eq!(count(&pool, queued, mine.global).await, 1);
    // Each unpromoted `metrix-mem remember`, and the risky MCP save that
    // failed the write-time gate (EX-14), was queued for the judge.
    let judged = "SELECT count(*) FROM memory_learning_queue WHERE binding_id=$1 AND kind='memory.agent_write_judge'";
    assert_eq!(count(&pool, judged, mine.global).await, 1);
    assert_eq!(count(&pool, judged, mine.project).await, 4);

    let (u, t, h, r, p) = (
        url.clone(),
        token.clone(),
        home.clone(),
        repo.clone(),
        mine.project_id.clone(),
    );
    let read = tokio::task::spawn_blocking(move || driver("read", &u, &t, &h, &r, &p))
        .await
        .unwrap();
    assert!(
        text(&read["recall_global"]).contains("plain English"),
        "{read}"
    );
    assert!(!text(&read["recall_global"]).contains("deploy/compat"));
    assert!(
        text(&read["recall_project"]).contains("deploy/compat"),
        "{read}"
    );
    assert!(!text(&read["recall_project"]).contains("plain English"));
    assert!(text(&read["agent_recall"]).contains("Compat project fact"));
    assert!(text(&read["agent_recall"]).contains("Compat global fact"));
    assert!(
        text(&read["mcp_recall"]).contains("Compat MCP fact"),
        "{read}"
    );
    assert_eq!(read["session_hook"]["code"], 0);
    assert!(text(&read["session_hook"]).contains("Compat project fact"));
    // Items: read, pin (owner curation), staleness signal.
    assert_eq!(read["item"]["title"], "Compat promoted fact", "{read}");
    assert_eq!(read["item"]["scope"]["type"], "project");
    assert_eq!(read["pin"]["pinned"], true, "{read}");
    assert_eq!(read["stale"]["staleness_flag"], "contradicted", "{read}");
    assert!(
        !text(&read["stale_recall"]).contains("release notes"),
        "stale recall: {}",
        read["stale_recall"]
    );
    assert!(read["fresh"]["staleness_flag"].is_null(), "{read}");
    let items = read["items"].as_array().unwrap();
    assert!(items.len() >= 4, "{read}");
    assert!(items
        .iter()
        .all(|i| i["scope"]["type"].is_string() && i["is_latest"] == true));
    assert_eq!(read["all_items"].as_array().unwrap().len(), items.len());
    assert_eq!(read["digest"][0]["title"], "Compat promoted fact", "{read}");
    assert_eq!(read["digest"][0]["pinned"], true);
    for key in ["cli_context", "cli_doctor", "cli_status"] {
        assert_eq!(read[key]["code"], 0, "{key}: {read}");
    }
    assert!(text(&read["cli_context"]).contains("Compat promoted fact"));
    let doctor: Value =
        serde_json::from_str(read["cli_doctor"]["stdout"].as_str().unwrap()).unwrap();
    assert_eq!(doctor["authenticated"], true, "{doctor}");
    assert_eq!(doctor["embedder"], "lexical");
    let status: Value =
        serde_json::from_str(read["cli_status"]["stdout"].as_str().unwrap()).unwrap();
    assert_eq!(status["authenticated"], true, "{status}");
    // Forget archives; correct replaces the old fact.
    assert!(read["forget"]["forgotten"].is_string(), "{read}");
    assert!(!text(&read["forgotten_recall"]).contains("restarts nightly"));
    assert!(read["correct"]["new_item_id"].is_string(), "{read}");
    assert!(read["correct"]["superseded"].is_string(), "{read}");
    assert!(text(&read["corrected_recall"]).contains("deploy/compat-v2"));
    assert!(
        !text(&read["corrected_recall"]).contains("deploy/compat."),
        "{read}"
    );
    // The local file memory hook path: create, edit, delete.
    assert_eq!(read["sync_create"][0]["result"], "created", "{read}");
    assert_eq!(read["sync_edit"][0]["result"], "corrected", "{read}");
    assert_eq!(read["sync_delete"][0]["result"], "archived", "{read}");
    // Context pack (owner, agent tool, CLI, prompt hook), proactive, embeddings.
    assert!(read["context_pack"]["pack_id"].is_string(), "{read}");
    assert!(read["agent_context_pack"]["pack_id"].is_string(), "{read}");
    assert_eq!(read["cli_context_pack"]["code"], 0, "{read}");
    assert_eq!(read["pack_hook"]["code"], 0);
    assert!(
        text(&read["pack_hook"]).contains("task context pack"),
        "{read}"
    );
    assert!(read["proactive"]["surfaced"].is_array(), "{read}");
    assert_eq!(read["embedder"]["status"], "lexical", "{read}");

    server.abort();
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn front_door_refuses_cross_account_wrong_scope_revoked_expired_and_non_serving() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let mine = account(&pool).await;
    let theirs = account(&pool).await;
    let serving = Authority::with_context(RuntimeAuthority::serving(pool.clone()));
    let token = credential(&pool, mine.tenant, "current").await;
    let other = credential(&pool, theirs.tenant, "current").await;
    let recall = |scope: Value| json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"recall","arguments":{"query":"anything","scope":scope}}});

    let ok = call(
        &serving,
        "POST",
        "/api/v1/memory/mcp",
        &token,
        Some(recall(json!({"type":"project","id":mine.project_id}))),
    )
    .await;
    assert_eq!(ok.0, StatusCode::OK, "{}", ok.1);
    // Another account's project and an unprovisioned project select nothing.
    for scope in [
        json!({"type":"project","id":theirs.project_id}),
        json!({"type":"project","id":"never-provisioned"}),
        json!({"type":"business_context","id":"x"}),
    ] {
        let (status, _) = call(
            &serving,
            "POST",
            "/api/v1/memory/mcp",
            &token,
            Some(recall(scope)),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let (status, _) = call(
        &serving,
        "GET",
        &format!(
            "/api/v1/memories?query=x&scope_type=project&scope_id={}",
            theirs.project_id
        ),
        &token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // Another account's item and candidate are not found; neither list shows them.
    let (status, theirs_written) = call(
        &serving,
        "POST",
        "/api/v1/memories",
        &other,
        Some(json!({"content":"Their private fact stays theirs.","title":"Theirs","scope":{"type":"project","id":theirs.project_id}})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{theirs_written}");
    let their_candidate = theirs_written["candidate_id"].as_str().unwrap();
    let (_, promoted) = call(
        &serving,
        "POST",
        &format!("/api/v1/memory/candidates/{their_candidate}/promote"),
        &other,
        Some(json!({})),
    )
    .await;
    let their_item = promoted["item"]["id"].as_str().unwrap();
    for (method, path) in [
        ("GET", format!("/api/v1/memory/items/{their_item}")),
        ("PATCH", format!("/api/v1/memory/items/{their_item}")),
        (
            "POST",
            format!("/api/v1/memory/items/{their_item}/staleness-signal"),
        ),
        (
            "POST",
            format!("/api/v1/memory/candidates/{their_candidate}/reject"),
        ),
    ] {
        let (status, _) = call(
            &serving,
            method,
            &path,
            &token,
            Some(json!({"status":"archived"})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}");
    }
    for path in [
        "/api/v1/memory/items?limit=200",
        "/api/v1/memory/candidates?status=all",
    ] {
        let (status, body) = call(&serving, "GET", path, &token, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!body.to_string().contains("Their private fact"), "{path}");
    }
    let (status, _) = call(
        &serving,
        "GET",
        "/api/v1/memory/items/mem_..%2Fx",
        &token,
        None,
    )
    .await;
    assert!(status.is_client_error());
    // Revoked, expired and other-account-only credentials are refused, and
    // refusal is 403 so the Metrix client never retries with an owner login.
    for state in ["revoked", "expired"] {
        let bad = credential(&pool, mine.tenant, state).await;
        for (method, path, body) in [
            ("POST", "/api/v1/memory/mcp", Some(recall(Value::Null))),
            ("GET", "/api/v1/memory/items", None),
            ("GET", "/api/v1/memory/candidates", None),
            (
                "POST",
                "/api/v1/memory/context-pack",
                Some(json!({"subject":{"kind":"free_text","text":"x","path_hints":[]}})),
            ),
        ] {
            let (status, _) = call(&serving, method, path, &bad, body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{state} {path}");
        }
    }
    let (status, _) = call(
        &serving,
        "POST",
        "/api/v1/memory/mcp",
        &format!("memagent_{}", Uuid::new_v4().simple()),
        Some(recall(Value::Null)),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // A closed binding refuses through its own Fence.
    serving::disable(&pool, mine.project).await.unwrap();
    for (method, path, body) in [
        (
            "POST",
            "/api/v1/memory/mcp",
            Some(recall(json!({"type":"project","id":mine.project_id}))),
        ),
        (
            "POST",
            "/api/v1/memory/working-set-handoff",
            Some(
                json!({"summary":"x","scope":{"type":"project","id":mine.project_id},"idempotency_key":"k"}),
            ),
        ),
    ] {
        let (status, _) = call(&serving, method, path, &token, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
    }
    // An agent or ADE credential is not a compatibility credential.
    let (status, _) = call(
        &serving,
        "GET",
        "/api/v1/memories?query=x",
        &crate::auth::hash_secret("x"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // Only a serving process mounts the front door.
    let fixture = Authority::new(pool.clone());
    for (method, path) in [
        ("POST", "/api/v1/memory/mcp"),
        ("GET", "/api/v1/memory/items"),
        ("GET", "/api/v1/memory/candidates"),
    ] {
        let (status, _) = call(&fixture, method, path, &token, Some(recall(Value::Null))).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }
    let _ = theirs.global;
}

// ---- Host writes from an agent grant (EX-10's native host route) ----------

#[tokio::test]
async fn host_writes_from_an_agent_grant_follow_the_agent_promotion_rules() {
    use crate::memory::candidates::{HostAttestation, HostPromotion};
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let mine = account(&pool).await;
    let serving = Authority::with_context(RuntimeAuthority::serving(pool.clone()));
    let attested = HostAttestation {
        credential_id: Uuid::new_v4(),
        agent: "claude".into(),
    };
    for (binding, applicability) in [(mine.project, "project"), (mine.global, "owner_preference")] {
        // The host's per-binding agent grant, as EX-10 provisions it.
        let grant = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,token_hash,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'agent',$4,$5,ARRAY['recall','remember','correct','forget'],ARRAY['normal','internal'],false,now()+interval '1 hour')")
            .bind(grant).bind(binding).bind(Uuid::new_v4()).bind(crate::auth::hash_secret(&Uuid::new_v4().to_string())).bind(Uuid::new_v4())
            .execute(&pool).await.unwrap();
        let (scope, fence) = serving.grant_principal(grant).await.unwrap();
        let write = |key: String, tool: &'static str, args: Value, promotion| {
            let (store, scope, fence, attested) = (
                serving.store.clone(),
                scope.clone(),
                fence.clone(),
                attested.clone(),
            );
            async move {
                store
                    .host_write(&scope, &fence, &key, tool, &args, promotion, &attested)
                    .await
            }
        };
        // MCP remember: live at once, agent-written, attested by the host.
        let live = write(
            format!("live-{binding}"),
            "remember",
            json!({"content":"Host fact: the release checklist lives in docs/release.md.","title":"Host fact"}),
            HostPromotion::WriteTime,
        )
        .await
        .unwrap();
        assert_eq!(live["remember"]["status"], "accepted", "{live}");
        let item = live["remember"]["memory_item_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let (trust, authority, kind, source): (String, String, String, String) = sqlx::query_as("SELECT v.payload->>'trust_tier',v.payload->>'source_authority',v.payload#>>'{applicability,kind}',s.payload->>'source_type' FROM memory_item_versions v JOIN memory_item_sources s ON s.item_id=v.id WHERE v.id=$1 AND s.payload->>'source_type'='host_memory_client'")
            .bind(&item).fetch_one(&pool).await.unwrap();
        assert_eq!(
            (
                trust.as_str(),
                authority.as_str(),
                kind.as_str(),
                source.as_str()
            ),
            (
                "derived_trusted",
                "agent",
                applicability,
                "host_memory_client"
            )
        );
        // `metrix-mem remember`: queued for the judge.
        let judged = write(
            format!("judged-{binding}"),
            "remember",
            json!({"content":"Host judged: the nightly backup runs at two.","title":"Host judged"}),
            HostPromotion::Judge,
        )
        .await
        .unwrap();
        assert_eq!(judged["remember"]["status"], "candidate", "{judged}");
        let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_learning_queue WHERE binding_id=$1 AND kind='memory.agent_write_judge' AND subject=$2")
            .bind(binding).bind(judged["remember"]["candidate_id"].as_str().unwrap()).fetch_one(&pool).await.unwrap();
        assert_eq!(queued, 1);
        // A correction waits for the owner; forget archives at once.
        let corrected = write(
            format!("correct-{binding}"),
            "correct",
            json!({"memory_item_id":item,"content":"Host fact: the release checklist moved to docs/releasing.md."}),
            HostPromotion::WriteTime,
        )
        .await
        .unwrap();
        assert_eq!(corrected["correct"]["status"], "candidate", "{corrected}");
        assert_eq!(corrected["correct"]["review_required"], true);
        let forgot = write(
            format!("forget-{binding}"),
            "forget",
            json!({"memory_item_id":item}),
            HostPromotion::WriteTime,
        )
        .await
        .unwrap();
        assert_eq!(forgot["forget"]["status"], "archived", "{forgot}");
        // Refused: another scope, a caller-supplied admission, an owner grant.
        let wrong = write(
            format!("wrong-{binding}"),
            "remember",
            json!({"content":"Elsewhere.","scope":{"type":"project","id":"elsewhere"}}),
            HostPromotion::WriteTime,
        )
        .await;
        assert!(
            matches!(wrong, Err(crate::memory::store::items::Error::Denied)),
            "{wrong:?}"
        );
        let forged = write(
            format!("forged-{binding}"),
            "remember",
            json!({"content":"Forged.","admission_id":Uuid::new_v4()}),
            HostPromotion::WriteTime,
        )
        .await;
        assert!(forged.is_err());
        let owner: Uuid = sqlx::query_scalar(
            "SELECT id FROM memory_facade_grants WHERE binding_id=$1 AND actor_kind='owner'",
        )
        .bind(binding)
        .fetch_one(&pool)
        .await
        .unwrap();
        let (owner_scope, owner_fence) = serving.grant_principal(owner).await.unwrap();
        let refused = serving
            .store
            .host_write(
                &owner_scope,
                &owner_fence,
                "owner",
                "remember",
                &json!({"content":"Owner relay is not a host write."}),
                HostPromotion::WriteTime,
                &attested,
            )
            .await;
        assert!(matches!(
            refused,
            Err(crate::memory::store::items::Error::Denied)
        ));
    }
}

// ---- Front-door learning with fake models ----------------------------------

mod learning {
    use super::*;
    use crate::memory::{
        jobs::startup::learning_registry_with_context,
        ports::Permit,
        providers::{
            credentials::{Custody, Material},
            registry::{adapters, Providers},
        },
    };
    use memory_protocol::memory::providers::{
        generation::{Mode as GenerationMode, Request as GenerationRequest, Retention},
        Assignment, Capability, Cost, Limits, Model as AssignedModel, Placement, Policy, Surface,
    };
    use std::{collections::BTreeMap, sync::Arc, sync::Mutex};

    /// Distill returns one fact per captured session; the quality judge
    /// returns the configured score. No network, no real provider.
    struct Models {
        score: Mutex<f64>,
    }
    fn pin(model: &str) -> AssignedModel {
        AssignedModel {
            provider: "fixture".into(),
            model: model.into(),
            model_revision: "r1".into(),
            catalog_revision: "c1".into(),
            parameters: BTreeMap::new(),
            capability: Capability::StructuredGeneration,
            placement: Placement::SelfHosted,
            endpoint: "http://127.0.0.1:12345/model".into(),
            region: "fixture-region".into(),
            credential: None,
            space: None,
        }
    }
    #[async_trait::async_trait]
    impl adapters::Adapter for Models {
        fn catalog(&self) -> Vec<adapters::CatalogEntry> {
            ["fixture-producer", "fixture-judge"]
                .into_iter()
                .map(|model| adapters::CatalogEntry {
                    model: model.into(),
                    revision: "r1".into(),
                    catalog_revision: "c1".into(),
                    capability: Capability::StructuredGeneration,
                    allowed_parameters: vec![],
                    endpoints: vec![adapters::Endpoint {
                        url: "http://127.0.0.1:12345/model".into(),
                        region: "fixture-region".into(),
                        placement: Placement::SelfHosted,
                    }],
                })
                .collect()
        }
        fn synthetic_probe(&self, _: &AssignedModel) -> Value {
            crate::memory::providers::generation::synthetic(GenerationMode::Distill)
        }
        fn generation_modes(&self, _: &AssignedModel) -> Vec<GenerationMode> {
            GenerationMode::ALL.to_vec()
        }
        fn generation_retention(&self, _: &AssignedModel) -> Option<Retention> {
            Some(Retention::CollectionDenied)
        }
        fn sends(&self, _: &AssignedModel, _: &Value) -> bool {
            true
        }
        async fn call(
            &self,
            _: &Permit<'_>,
            m: &AssignedModel,
            _: Option<&Material>,
            input: &Value,
        ) -> std::result::Result<adapters::Reply, adapters::Failure> {
            let request: GenerationRequest = serde_json::from_value(input.clone()).unwrap();
            let output = match request.mode {
                GenerationMode::Distill => {
                    assert_eq!(m.model, "fixture-producer");
                    let (title, content) = if input.to_string().contains("GLOBALSESSION") {
                        (
                            "Owner archive habit",
                            "The owner archives the downloads folder every month.",
                        )
                    } else {
                        (
                            "Project test runner",
                            "The project test suite runs with cargo nextest.",
                        )
                    };
                    json!({"facts":[{"title":title,"content":content,"summary":"","tags":[],"kind":"semantic"}]})
                }
                GenerationMode::Quality => {
                    assert_eq!(m.model, "fixture-judge");
                    json!({"results":[{"id":input["evidence"]["candidates"][0]["id"],"score":*self.score.lock().unwrap(),"reason":"Fixture judgment."}]})
                }
                other => panic!("unexpected generation mode {other:?}"),
            };
            Ok(adapters::Reply {
                value: json!({"output":output}),
                observed_model: m.model.clone(),
                billed_tokens: None,
                observed_revision: m.model_revision.clone(),
                cost: Cost::Observed { microusd: 1 },
            })
        }
    }

    /// The owner-approved model setup the operator applies per binding:
    /// policy, extraction and judge assignments, and open worker egress.
    async fn configure(pool: &sqlx::PgPool, mine: &Account) {
        let policy = Policy {
            cloud_allowed: false,
            endpoints: vec!["http://127.0.0.1:12345/model".into()],
            regions: vec!["fixture-region".into()],
            sensitivities: vec!["normal".into(), "internal".into(), "sensitive".into()],
            diagnostic_body_capture: false,
            limits: Limits {
                requests_per_hour: 1000,
                concurrency: 4,
                spend_microusd_per_hour: 10000,
                max_attempts: 1,
                timeout_ms: 5000,
            },
        };
        for scope in [mine.tenant, mine.global, mine.project] {
            sqlx::query(
                "INSERT INTO memory_provider_policies(tenant_id,scope_id,policy) VALUES($1,$2,$3)",
            )
            .bind(mine.tenant)
            .bind(scope)
            .bind(json!(policy))
            .execute(pool)
            .await
            .unwrap();
        }
        for binding in [mine.global, mine.project] {
            for (surface, model) in [
                (Surface::Distill, "fixture-producer"),
                (Surface::DistillQualityJudge, "fixture-judge"),
            ] {
                sqlx::query("INSERT INTO memory_provider_assignments(binding_id,surface,active_revision,active) VALUES($1,$2,1,$3)")
                    .bind(binding).bind(surface.key()).bind(json!(Assignment::Model{selection:Box::new(pin(model))}))
                    .execute(pool).await.unwrap();
            }
            sqlx::query("INSERT INTO memory_job_egress(binding_id,model_allowed,cloud_allowed) VALUES($1,true,false)")
                .bind(binding).execute(pool).await.unwrap();
        }
    }

    /// One scheduler pass and every runnable job step, as the worker loop does.
    async fn drain(worker: &crate::memory::jobs::Worker, pool: &sqlx::PgPool) {
        // Skip the short delay that lets an immediate owner promote win.
        sqlx::query("UPDATE memory_learning_queue SET available_at=clock_timestamp()")
            .execute(pool)
            .await
            .unwrap();
        for _ in 0..20 {
            worker.dispatch_learning().await.unwrap();
            let mut ran = false;
            while worker.run_one().await.unwrap() {
                ran = true;
            }
            if !ran {
                break;
            }
        }
    }

    async fn status(pool: &sqlx::PgPool, candidate: &str) -> (String, bool) {
        sqlx::query_as(
            "SELECT status,owner_action_required FROM memory_write_candidates WHERE id=$1",
        )
        .bind(candidate)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn judge_promotes_or_rejects_writes_and_extraction_files_sessions_under_the_binding() {
        // dispatch_learning/run_one intentionally claim across bindings. Unique
        // account IDs do not isolate this worker from another test's queue.
        let (pool, _scratch) =
            crate::db::scratch::ScratchDatabase::migrated("compatlearning").await;
        let mine = account(&pool).await;
        configure(&pool, &mine).await;
        let token = credential(&pool, mine.tenant, "current").await;
        let context = RuntimeAuthority::serving(pool.clone());
        let models = Arc::new(Models {
            score: Mutex::new(0.9),
        });
        let providers = Providers::with_context(
            context.clone(),
            Arc::new(Custody::fixture()),
            BTreeMap::from([(
                "fixture".to_string(),
                models.clone() as Arc<dyn adapters::Adapter>,
            )]),
        );
        let (registry, _) = learning_registry_with_context(context.clone(), providers).unwrap();
        let worker = crate::memory::jobs::Worker::with_context(context.clone(), registry).unwrap();
        let front = Authority::with_context(context);
        let remember = |content: &str, scope: Value| json!({"content":content,"title":content.split(':').next().unwrap(),"scope":scope});
        let project = json!({"type":"project","id":mine.project_id});

        // One judge vote (EX-14): 0.70 or above goes live, 0.50 to 0.70 goes
        // live at lower confidence, anything lower is rejected. Nothing waits.
        let mut decided = vec![];
        for (score, content, scope) in [
            (
                0.9,
                "Judged keep: the backup runbook lives in docs/ops/backups.md.",
                Value::Null,
            ),
            (
                0.1,
                "Judged drop: tried a few things this afternoon.",
                project.clone(),
            ),
            (
                0.5,
                "Judged unsure: the staging host may move next quarter.",
                project.clone(),
            ),
            (
                0.4,
                "Judged weak: the staging host felt slow on Tuesday.",
                project.clone(),
            ),
        ] {
            let (code, body) = call(
                &front,
                "POST",
                "/api/v1/memories",
                &token,
                Some(remember(content, scope)),
            )
            .await;
            assert_eq!(code, StatusCode::CREATED, "{body}");
            assert_eq!(body["review_required"], true);
            *models.score.lock().unwrap() = score;
            drain(&worker, &pool).await;
            decided.push(status(&pool, body["candidate_id"].as_str().unwrap()).await);
        }
        assert_eq!(decided[0], ("promoted".into(), false));
        assert_eq!(decided[1], ("rejected".into(), false));
        assert_eq!(decided[2], ("promoted".into(), false));
        assert_eq!(decided[3], ("rejected".into(), false));
        let confidence: String = sqlx::query_scalar("SELECT payload#>>'{metadata,automatic_decision,confidence}' FROM memory_item_versions WHERE binding_id=$1 AND is_latest AND payload->>'content' LIKE 'Judged unsure%'")
            .bind(mine.project).fetch_one(&pool).await.unwrap();
        assert_eq!(confidence, "midband");
        let (trust, actor, score): (String, String, f64) = sqlx::query_as("SELECT payload->>'trust_tier',payload->>'created_by_actor_type',(payload#>>'{metadata,independent_quality,score}')::float8 FROM memory_item_versions WHERE binding_id=$1 AND is_latest AND payload->>'content' LIKE 'Judged keep%'")
            .bind(mine.global).fetch_one(&pool).await.unwrap();
        assert_eq!(
            (trust.as_str(), actor.as_str(), score),
            ("derived_trusted", "agent", 0.9)
        );
        let (code, body) = call(
            &front,
            "GET",
            "/api/v1/memories?query=backup%20runbook&include_content=true",
            &token,
            None,
        )
        .await;
        assert_eq!(code, StatusCode::OK);
        assert!(body.to_string().contains("docs/ops/backups.md"), "{body}");

        // Captured sessions: extraction (producer) and judging (judge), filed
        // under the project and the global binding rather than one session.
        *models.score.lock().unwrap() = 0.9;
        for (summary, scope) in [
            (
                "PROJECTSESSION Result: set up the test runner.",
                project.clone(),
            ),
            (
                "GLOBALSESSION Result: tidied the downloads folder.",
                Value::Null,
            ),
        ] {
            let mut handoff = json!({"summary":summary,"trigger":"process_exit","idempotency_key":summary,"metadata":{"agent":"claude","session_id":summary}});
            if !scope.is_null() {
                handoff["scope"] = scope;
            }
            let (code, body) = call(
                &front,
                "POST",
                "/api/v1/memory/working-set-handoff",
                &token,
                Some(handoff),
            )
            .await;
            assert_eq!(code, StatusCode::OK, "{body}");
        }
        drain(&worker, &pool).await;
        let submitted: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_learning_queue WHERE kind='memory.consolidate' AND state='submitted' AND binding_id IN ($1,$2)")
            .bind(mine.global).bind(mine.project).fetch_one(&pool).await.unwrap();
        assert_eq!(submitted, 2);
        for (binding, kind, content) in [
            (mine.project, "project", "cargo nextest"),
            (
                mine.global,
                "owner_preference",
                "downloads folder every month",
            ),
        ] {
            let (applicability, actor): (String, String) = sqlx::query_as("SELECT payload#>>'{applicability,kind}',payload->>'created_by_actor_type' FROM memory_item_versions WHERE binding_id=$1 AND is_latest AND status='active' AND payload->>'content' LIKE '%' || $2 || '%'")
                .bind(binding).bind(content).fetch_one(&pool).await.unwrap();
            assert_eq!(
                (applicability.as_str(), actor.as_str()),
                (kind, "memory_consolidation_worker")
            );
        }
        let (code, body) = call(
            &front,
            "GET",
            &format!(
                "/api/v1/memories?query=nextest&include_content=true&scope_type=project&scope_id={}",
                mine.project_id
            ),
            &token,
            None,
        )
        .await;
        assert_eq!(code, StatusCode::OK);
        assert!(body.to_string().contains("cargo nextest"), "{body}");
        let (_, body) = call(
            &front,
            "GET",
            "/api/v1/memories?query=downloads&include_content=true",
            &token,
            None,
        )
        .await;
        assert!(body.to_string().contains("every month"), "{body}");

        // A changed policy abandons queued work instead of acting on old
        // authority, and the proposal is rejected with that reason (EX-14).
        let (_, later) = call(
            &front,
            "POST",
            "/api/v1/memories",
            &token,
            Some(remember("Judged later: policy changes first.", Value::Null)),
        )
        .await;
        serving::enable(&pool, mine.global, false).await.unwrap();
        drain(&worker, &pool).await;
        let abandoned: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM memory_learning_queue WHERE binding_id=$1 AND state='abandoned'",
        )
        .bind(mine.global)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(abandoned, 1);
        assert_eq!(
            status(&pool, later["candidate_id"].as_str().unwrap()).await,
            ("rejected".into(), false)
        );
    }
}
