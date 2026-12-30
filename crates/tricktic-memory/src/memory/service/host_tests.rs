//! EX-10: the native client in host mode (sessions started outside the ADE)
//! against a disposable serving process, for a global and a project binding.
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
    "memory.mark_useful",
];

pub(super) struct Account {
    pub(super) tenant: Uuid,
    pub(super) global: Uuid,
    pub(super) project: Uuid,
    pub(super) project_id: String,
}

/// One provisioned account with a global and a project binding, each with an
/// owner grant, enabled as `memory-service enable-binding` does.
pub(super) async fn account(pool: &sqlx::PgPool) -> Account {
    let owner = format!("owner-{}", Uuid::new_v4());
    let project_id = format!("repo-{}", &Uuid::new_v4().simple().to_string()[..12]);
    let user: Uuid = sqlx::query_scalar(
        "INSERT INTO users(display_name) VALUES('synthetic host owner') RETURNING id",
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

pub(super) async fn host_credential(
    pool: &sqlx::PgPool,
    tenant: Uuid,
    state: &str,
) -> (Uuid, String) {
    let token = format!("memhost_{}", Uuid::new_v4().simple());
    let (expires, revoked) = match state {
        "expired" => ("clock_timestamp()-interval '1 second'", "NULL"),
        "revoked" => ("clock_timestamp()+interval '1 hour'", "clock_timestamp()"),
        _ => ("clock_timestamp()+interval '1 hour'", "NULL"),
    };
    let id = Uuid::new_v4();
    sqlx::query(&format!("INSERT INTO memory_host_credentials(id,account_id,token_hash,expires_at,revoked_at) VALUES($1,$2,$3,{expires},{revoked})"))
        .bind(id).bind(tenant).bind(crate::auth::hash_secret(&token)).execute(pool).await.unwrap();
    (id, token)
}

pub(super) async fn call(
    a: &Authority,
    method: &str,
    path: &str,
    token: &str,
    scope: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = axum::http::Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(scope) = scope {
        request = request.header("x-memory-scope", scope);
    }
    let response = a
        .clone()
        .router()
        .oneshot(
            request
                .body(match body {
                    Some(b) => axum::body::Body::from(b.to_string()),
                    None => axum::body::Body::empty(),
                })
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

/// Owner review outside the client: promote every pending candidate.
async fn promote_all(a: &Authority, binding: Uuid) -> usize {
    let grant: Uuid = sqlx::query_scalar(
        "SELECT id FROM memory_facade_grants WHERE binding_id=$1 AND actor_kind='owner'",
    )
    .bind(binding)
    .fetch_one(&a.pool)
    .await
    .unwrap();
    let (scope, fence) = a.grant_principal(grant).await.unwrap();
    let owner =
        |method: &str, path: String, query: Option<String>, body: Value, key: Option<String>| {
            Dispatch {
                contract_version: ADAPTER_VERSION.into(),
                request_id: Uuid::new_v4(),
                scope: scope.clone(),
                fence: fence.clone(),
                method: method.into(),
                path,
                query,
                body,
                idempotency_key: key,
                expected_revision: None,
                stream_cursor: None,
            }
        };
    let list = a
        .store
        .dispatch_writes(owner(
            "GET",
            "/api/v1/memory/candidates".into(),
            Some("status=pending".into()),
            Value::Null,
            None,
        ))
        .await
        .unwrap();
    let pending: Vec<(String, Value)> = list.body["items"]
        .as_array()
        .unwrap_or_else(|| panic!("candidate list: {}", list.body))
        .iter()
        .map(|c| (c["id"].as_str().unwrap().to_owned(), c["revision"].clone()))
        .collect();
    for (id, revision) in &pending {
        let reply = a
            .store
            .dispatch_writes(owner(
                "POST",
                format!("/api/v1/memory/candidates/{id}/promote"),
                None,
                json!({"expected_revision":revision}),
                Some(format!("promote-{id}")),
            ))
            .await
            .unwrap_or_else(|e| panic!("promote {id}: {e:?}"));
        assert_eq!(reply.status, 200, "{}", reply.body);
    }
    pending.len()
}

fn git(dir: &std::path::Path, home: &std::path::Path, args: &[&str]) {
    assert!(std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("HOME", home)
        .status()
        .unwrap()
        .success());
}

fn driver(phase: &str, url: &str, token: &str, home: &std::path::Path, project: &str) -> Value {
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../clients/agent/fixtures/host-driver/driver.py");
    let out = std::process::Command::new("python3")
        .arg(script)
        .args([phase, home.join("work").to_str().unwrap(), project])
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("TRICKTIC_TEST_URL", url)
        .env("TRICKTIC_TEST_TOKEN", token)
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

/// Every recall receipt id a recall or context-pack reply names.
fn recall_ids(v: &Value, out: &mut Vec<Uuid>) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                match (k.as_str(), x.as_str().and_then(|s| s.parse().ok())) {
                    ("recall_id", Some(id)) => out.push(id),
                    _ => recall_ids(x, out),
                }
            }
        }
        Value::Array(a) => a.iter().for_each(|x| recall_ids(x, out)),
        _ => {}
    }
}

async fn handoffs(pool: &sqlx::PgPool, binding: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM memory_capture_handoffs h JOIN memory_capture_sources s ON s.id=h.source_id WHERE s.binding_id=$1 AND h.payload IS NOT NULL").bind(binding).fetch_one(pool).await.unwrap()
}

#[tokio::test]
async fn native_client_serves_project_and_global_memory_for_host_sessions() {
    let (pool, _scratch) = crate::db::scratch::ScratchDatabase::migrated("hostsessions").await;
    // Several agents find the same memory here; each session's own link counts,
    // not the time between two grades of one memory (EX-300).
    sqlx::query("UPDATE memory_usefulness_grading SET enabled=true,regrade_after=interval '0' WHERE singleton")
        .execute(&pool)
        .await
        .unwrap();
    let mine = account(&pool).await;
    let serving = Authority::with_context(RuntimeAuthority::serving(pool.clone()));
    let (credential, token) = host_credential(&pool, mine.tenant, "current").await;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = serving.clone().router();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let home = std::env::temp_dir().join(format!("mem10-home-{}", Uuid::new_v4()));
    let work = home.join("work");
    for (dir, origin) in [
        (mine.project_id.as_str(), Some(mine.project_id.as_str())),
        ("never-provisioned", Some("never-provisioned")),
        ("plain", None),
    ] {
        let path = work.join(dir);
        std::fs::create_dir_all(&path).unwrap();
        if let Some(origin) = origin {
            git(&path, &home, &["init", "-q"]);
            git(
                &path,
                &home,
                &[
                    "remote",
                    "add",
                    "origin",
                    &format!("https://example.invalid/owner/{origin}.git"),
                ],
            );
        }
    }

    let (u, t, h, p) = (
        url.clone(),
        token.clone(),
        home.clone(),
        mine.project_id.clone(),
    );
    let written = tokio::task::spawn_blocking(move || driver("write", &u, &t, &h, &p))
        .await
        .unwrap();
    let tools: Vec<&str> = written["mcp_list"]["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("{written}"))
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    for tool in [
        "recall",
        "remember",
        "correct",
        "forget",
        "memory.mark_useful",
        "context_pack",
    ] {
        assert!(tools.contains(&tool), "{tool}: {written}");
    }
    // MCP saves pass the write-time gate and are live at once; tricktic-mem
    // saves wait for the judge. Both are agent proposals, in project and global.
    // AGY's saves run the MCP server exactly as its installer registered it.
    assert_eq!(written["agy_install"]["registered"], true, "{written}");
    for key in [
        "mcp_remember_project",
        "mcp_remember_global",
        "agy_mcp_remember_project",
        "agy_mcp_remember_global",
    ] {
        assert_eq!(
            written[key]["result"]["structuredContent"]["remember"]["status"], "accepted",
            "{key}: {written}"
        );
    }
    for key in ["cli_remember_project", "cli_remember_global"] {
        assert_eq!(written[key]["code"], 0, "{key}: {written}");
    }
    // EX-18: a repository the account never used gets its project on the
    // first save.
    assert_eq!(
        written["cli_remember_unprovisioned"]["code"], 0,
        "{written}"
    );
    assert_eq!(written["retired_pin"]["code"], 2);
    assert_eq!(written["candidates"]["code"], 2);
    for key in ["claude_stop", "claude_end", "muse_stop", "codex_prompt"] {
        assert_eq!(written[key]["code"], 0, "{key}: {written}");
    }
    // AGY hooks always answer AGY's neutral result; Stop never blocks a stop.
    assert_eq!(written["agy_pre"]["code"], 0, "{written}");
    for key in ["agy_stop", "agy_global_stop"] {
        assert_eq!(
            written[key]["reply"],
            json!({"decision": ""}),
            "{key}: {written}"
        );
    }
    // Sessions outside any repository are captured into global memory.
    assert_eq!(written["global_capture"], "captured", "{written}");
    assert_eq!(
        written["doctor"]["out"]["capture_outbox"]["capture-global"], 0,
        "{written}"
    );
    assert_eq!(written["doctor"]["out"]["capture_outbox"]["capture"], 0);

    // Only the two judge-queued tricktic-mem saves were pending for review.
    assert_eq!(promote_all(&serving, mine.global).await, 1);
    assert_eq!(promote_all(&serving, mine.project).await, 1);
    // Claude Stop and SessionEnd, Muse Stop, the Codex prompt checkpoint and
    // AGY's Stop; the global sessions' handoffs (Claude final, AGY Stop),
    // binding-wide.
    assert_eq!(handoffs(&pool, mine.project).await, 5);
    assert_eq!(handoffs(&pool, mine.global).await, 2);
    let agy: Vec<Uuid> = sqlx::query_scalar(
        "SELECT binding_id FROM memory_capture_sources WHERE agent='agy' AND binding_id=ANY($2) ORDER BY binding_id=$1",
    )
    .bind(mine.global)
    .bind(vec![mine.project, mine.global])
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(agy, vec![mine.project, mine.global]);
    let wide: bool = sqlx::query_scalar(
        "SELECT bool_and(binding_wide) FROM memory_capture_sources WHERE binding_id=ANY($1)",
    )
    .bind(vec![mine.project, mine.global])
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(wide);
    // The host acted only through agent grants it was issued, one per binding
    // (project, global and the project created on first use).
    let kinds: Vec<(String, bool)> = sqlx::query_as("SELECT g.actor_kind,g.capabilities @> ARRAY['memory.manage_content'] FROM memory_host_grants h JOIN memory_facade_grants g ON g.id=h.grant_id WHERE h.host_credential_id=$1").bind(credential).fetch_all(&pool).await.unwrap();
    assert_eq!(kinds.len(), 3);
    assert!(kinds.iter().all(|(k, admin)| k == "agent" && !admin));

    let (u, t, h, p) = (
        url.clone(),
        token.clone(),
        home.clone(),
        mine.project_id.clone(),
    );
    let read = tokio::task::spawn_blocking(move || driver("read", &u, &t, &h, &p))
        .await
        .unwrap();
    // Real MCP and CLI subprocesses identify the same provider session. The
    // canonical receipt UUID must equal capture's independently derived UUID.
    for (name, binding) in [
        (format!("project:{}", mine.project_id), mine.project),
        ("global_user".into(), mine.global),
    ] {
        let (status, _) = call(&serving, "POST", "/api/memory/v1/host/handoff", &token, Some(&name),
            Some(json!({"agent":"codex","session_id":read["recall_session"],"key":"mem21-link","phase":"final","summary":"Synthetic linkage test completed."}))).await;
        assert_eq!(status, StatusCode::OK);
        let mut receipt_sessions = Vec::new();
        for legs in [
            &read["mcp_recall"]["result"]["structuredContent"]["results"],
            &read["cli_recall"]["out"]["results"],
        ] {
            let leg = legs
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["scope"] == name)
                .unwrap();
            let id: Uuid = serde_json::from_value(
                leg["result"]["structuredContent"]["recall"]["recall_id"].clone(),
            )
            .unwrap();
            let linked: Option<Uuid> = sqlx::query_scalar("SELECT r.session_id FROM memory_retrieval_receipts r JOIN memory_capture_sources s ON s.binding_id=r.binding_id AND s.actor_id=r.actor_id AND s.session_id=r.session_id WHERE r.id=$1 AND r.binding_id=$2")
                .bind(id).bind(binding).fetch_one(&pool).await.unwrap();
            receipt_sessions.push(linked.unwrap());
        }
        assert_eq!(receipt_sessions[0], receipt_sessions[1]);
    }
    // EX-202: a handoff carries one Writer part of the conversation whole,
    // and anything beyond the summary limit is cut at a character boundary.
    let project = format!("project:{}", mine.project_id);
    for (key, summary) in [
        ("mem202-part", "例".repeat(6000)),
        ("mem202-over", "例".repeat(12000)),
    ] {
        let (status, _) = call(&serving, "POST", "/api/memory/v1/host/handoff", &token, Some(&project),
            Some(json!({"agent":"codex","session_id":"mem202-session","key":key,"phase":"final","summary":summary}))).await;
        assert_eq!(status, StatusCode::OK);
        let stored: String = sqlx::query_scalar("SELECT payload#>>'{handoff,summary}' FROM memory_capture_handoffs ORDER BY created_at DESC LIMIT 1")
            .fetch_one(&pool).await.unwrap();
        if summary.len() <= crate::memory::capture::SUMMARY_BYTES {
            assert_eq!(stored, summary);
        } else {
            assert!(
                stored.len() <= crate::memory::capture::SUMMARY_BYTES
                    && summary.starts_with(&stored)
            );
            assert!(stored.len() > crate::memory::capture::SUMMARY_BYTES - 3);
        }
    }
    let linked_hooks: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_receipts r WHERE r.binding_id=$1 AND hook AND EXISTS(SELECT 1 FROM memory_capture_sources s WHERE s.binding_id=r.binding_id AND s.actor_id=r.actor_id AND s.session_id=r.session_id)")
        .bind(mine.project).fetch_one(&pool).await.unwrap();
    assert!(linked_hooks > 0);

    // EX-53: deliberate lookups (MCP, CLI and AGY tools) carry the session
    // each agent names for itself, joined to that agent's capture source.
    let mut deliberate = std::collections::BTreeMap::<(String, Uuid), Uuid>::new();
    for (name, reply) in read["deliberate"].as_object().unwrap() {
        let agent = name.split('_').next().unwrap();
        let mut ids = vec![];
        recall_ids(reply, &mut ids);
        assert!(
            !ids.is_empty() || name.ends_with("_pack"),
            "{name}: {reply}"
        );
        for id in ids {
            let (binding, session, hook, source): (Uuid, Option<Uuid>, bool, Option<String>) = sqlx::query_as("SELECT r.binding_id,r.session_id,r.hook,(SELECT s.agent FROM memory_capture_sources s WHERE s.binding_id=r.binding_id AND s.actor_id=r.actor_id AND s.session_id=r.session_id LIMIT 1) FROM memory_retrieval_receipts r WHERE r.id=$1")
                .bind(id).fetch_one(&pool).await.unwrap();
            assert!(!hook, "{name}");
            assert_eq!(source.as_deref(), Some(agent), "{name}");
            let earlier = deliberate.insert((agent.into(), binding), session.unwrap());
            assert!(earlier.is_none() || earlier == session, "{name}");
        }
    }
    // Each agent's lookups on the project binding, packs included.
    for (agent, expected) in [("codex", 5), ("claude", 2), ("agy", 3)] {
        let session = deliberate[&(agent.to_string(), mine.project)];
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_receipts WHERE binding_id=$1 AND session_id=$2 AND NOT hook")
            .bind(mine.project).bind(session).fetch_one(&pool).await.unwrap();
        assert_eq!(n, expected, "{agent}");
    }
    // Without the caller's own evidence nothing is linked, never guessed.
    for (name, reply) in read["unlinked"].as_object().unwrap() {
        let mut ids = vec![];
        recall_ids(reply, &mut ids);
        assert!(!ids.is_empty(), "{name}: {reply}");
        for id in ids {
            let session: Option<Uuid> =
                sqlx::query_scalar("SELECT session_id FROM memory_retrieval_receipts WHERE id=$1")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(session, None, "{name}");
        }
    }
    // The scorecard's deliberate-use input counts these sessions, and a final
    // handoff queues the memories they found on purpose for grading.
    let now = time::OffsetDateTime::now_utc();
    let inputs: Value = sqlx::query_scalar(include_str!("../quality/inputs.sql"))
        .bind(mine.project)
        .bind(now - time::Duration::days(1))
        .bind(now + time::Duration::seconds(1))
        .fetch_one(&pool)
        .await
        .unwrap();
    let counted = inputs["live_quality"]["daily"]["deliberate_use"]["sessions_with_deliberate_use"]
        .as_i64()
        .unwrap();
    assert!(counted >= 3, "{inputs}");
    for (name, binding) in [
        (format!("project:{}", mine.project_id), mine.project),
        ("global_user".into(), mine.global),
    ] {
        for agent in ["claude", "agy"] {
            let (status, _) = call(&serving, "POST", "/api/memory/v1/host/handoff", &token, Some(&name),
                Some(json!({"agent":agent,"session_id":read["deliberate_sessions"][agent],"key":format!("mem53-{agent}"),"phase":"final","summary":"Synthetic deliberate session completed."}))).await;
            assert_eq!(status, StatusCode::OK);
        }
        for agent in ["codex", "claude", "agy"] {
            let session = deliberate[&(agent.to_string(), binding)];
            let graded: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_feedback_judge_queue q JOIN memory_retrieval_receipts r ON r.id=q.receipt_id WHERE r.binding_id=$1 AND r.session_id=$2 AND NOT r.hook")
                .bind(binding).bind(session).fetch_one(&pool).await.unwrap();
            assert!(graded > 0, "{agent} {name}");
        }
    }
    // A lexical anchor alone is insufficient for automatic injection; the
    // work-context query still reaches the project fact on every installed agent
    // surface. The generic global fact cannot cover the added repository/branch
    // terms at the unchanged strict cold-start cutoff; deliberate recall can.
    assert_eq!(read["weak_prompt"]["code"], 0);
    assert_eq!(read["weak_prompt"]["context"], "");
    let text = |v: &Value| v.to_string();
    for fact in ["Native project fact alpha", "Native global fact beta"] {
        assert!(text(&read["mcp_recall"]).contains(fact), "{fact}: {read}");
    }
    for key in ["claude_prompt", "muse_prompt", "codex_prompt", "agy_prompt"] {
        let context = read[key]["context"].as_str().unwrap();
        assert!(
            context.contains("Native project fact alpha"),
            "{key}: {context}"
        );
        assert!(
            !context.contains("Native global fact beta"),
            "{key}: {context}"
        );
    }
    assert_eq!(
        read["agy_prompt_again"]["reply"],
        read["agy_prompt"]["reply"]
    );
    for fact in ["AGY project fact epsilon", "AGY global fact zeta"] {
        assert!(
            text(&read["agy_mcp_recall"]).contains(fact),
            "{fact}: {read}"
        );
    }
    for fact in ["CLI project fact gamma", "CLI global fact delta"] {
        assert!(text(&read["cli_recall"]).contains(fact), "{fact}: {read}");
    }
    // Outside a repository, and in a new one, only global memory so far.
    assert!(text(&read["cli_recall_global"]).contains("CLI global fact delta"));
    assert!(!text(&read["cli_recall_global"]).contains("gamma"));
    assert!(text(&read["mcp_recall_unprovisioned"]).contains("beta"));
    assert!(!text(&read["mcp_recall_unprovisioned"]).contains("alpha"));
    assert!(
        read["rebrief"]["context"]
            .as_str()
            .unwrap()
            .contains("Earlier in this session you were asked"),
        "{read}"
    );
    assert!(read["ids"]["alpha"].is_string() && read["ids"]["beta"].is_string());
    assert!(read["mark_useful_global"]["result"].is_object(), "{read}");
    // A correction waits for the owner; forget archives.
    assert!(
        read["correct_global"]["result"]["structuredContent"]["correct"].is_object(),
        "{read}"
    );
    assert_eq!(read["forget_project"]["code"], 0, "{read}");
    assert!(text(&read["forget_project"]).contains("archived"), "{read}");
    assert_eq!(
        read["context_pack"]["result"]["structuredContent"]["schema_version"],
        "task-context-pack/v1",
        "{read}"
    );
    assert_eq!(read["cli_context_pack"]["code"], 0, "{read}");
    assert_eq!(
        read["cli_context_pack"]["out"]["schema_version"],
        "task-context-pack/v1"
    );
    assert_eq!(read["cli_context_pack_unknown_unit"]["code"], 1);
    assert!(read["cli_context_pack_unknown_unit"]["err"]
        .as_str()
        .unwrap()
        .starts_with("Memory request failed"));

    server.abort();
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn host_credential_refuses_other_accounts_revoked_expired_and_owner_routes() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let mine = account(&pool).await;
    let theirs = account(&pool).await;
    let serving = Authority::with_context(RuntimeAuthority::serving(pool.clone()));
    let (_, token) = host_credential(&pool, mine.tenant, "current").await;
    let project = format!("project:{}", mine.project_id);

    let (status, view) = call(
        &serving,
        "GET",
        "/api/memory/v1/binding",
        &token,
        Some(&project),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["scope"]["actor_kind"], "agent");
    assert_eq!(view["scope"]["binding_id"], json!(mine.project));
    let (status, view) = call(
        &serving,
        "GET",
        "/api/memory/v1/binding",
        &token,
        Some("global_user"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["scope"]["binding_id"], json!(mine.global));
    assert_eq!(view["scope"]["read_only"], false);

    // Another account's project is never selected (EX-18 creates this
    // account's own project of that name); a malformed scope is invalid; no
    // scope is not a host request at all.
    let (status, view) = call(
        &serving,
        "GET",
        "/api/memory/v1/binding",
        &token,
        Some(&format!("project:{}", theirs.project_id)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_ne!(view["scope"]["binding_id"], json!(theirs.project));
    for (scope, expected) in [
        ("project:../x".to_string(), StatusCode::BAD_REQUEST),
        ("business_context".into(), StatusCode::BAD_REQUEST),
    ] {
        let (status, _) = call(
            &serving,
            "GET",
            "/api/memory/v1/binding",
            &token,
            Some(&scope),
            None,
        )
        .await;
        assert_eq!(status, expected, "{scope}");
    }
    let (status, _) = call(
        &serving,
        "GET",
        "/api/memory/v1/binding",
        &token,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // Saves and handoffs name an agent from the fixed set; others are refused.
    for (path, body) in [
        (
            "/api/memory/v1/host/write",
            json!({"tool": "remember", "agent": "opencode", "arguments": {"content": "x"}}),
        ),
        (
            "/api/memory/v1/host/handoff",
            json!({"agent": "opencode", "session_id": "s", "key": "k", "phase": "checkpoint", "summary": "x"}),
        ),
    ] {
        let (status, _) = call(&serving, "POST", path, &token, Some(&project), Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
    }
    // Revoked, expired and unknown credentials are refused.
    for state in ["revoked", "expired"] {
        let (_, bad) = host_credential(&pool, mine.tenant, state).await;
        let (status, _) = call(
            &serving,
            "GET",
            "/api/memory/v1/binding",
            &bad,
            Some("global_user"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{state}");
    }
    let (status, _) = call(
        &serving,
        "GET",
        "/api/memory/v1/binding",
        "memhost_unknown",
        Some("global_user"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // The issued agent grant is not a bearer secret.
    let stored: String = sqlx::query_scalar("SELECT g.token_hash FROM memory_host_grants h JOIN memory_facade_grants g ON g.id=h.grant_id LIMIT 1").fetch_one(&pool).await.unwrap();
    let (status, _) = call(
        &serving,
        "GET",
        "/api/memory/v1/binding",
        &stored,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // Owner administration is not an agent capability.
    let (status, _) = call(
        &serving,
        "GET",
        "/api/memory/v1/candidates",
        &token,
        Some(&project),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // A closed binding refuses through its own Fence.
    serving::disable(&pool, mine.project).await.unwrap();
    let (status, _) = call(
        &serving,
        "GET",
        "/api/memory/v1/binding",
        &token,
        Some(&project),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // A revoked credential's issued grants stop at once.
    sqlx::query(
        "UPDATE memory_host_credentials SET revoked_at=clock_timestamp() WHERE account_id=$1",
    )
    .bind(mine.tenant)
    .execute(&pool)
    .await
    .unwrap();
    let (status, _) = call(
        &serving,
        "GET",
        "/api/memory/v1/binding",
        &token,
        Some("global_user"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // Only a serving process accepts host credentials.
    let (_, fresh) = host_credential(&pool, theirs.tenant, "current").await;
    let fixture = Authority::new(pool.clone());
    let (status, _) = call(
        &fixture,
        "GET",
        "/api/memory/v1/binding",
        &fresh,
        Some("global_user"),
        None,
    )
    .await;
    assert_ne!(status, StatusCode::OK);
}

#[tokio::test]
async fn host_bundle_is_published_with_digest_allowlist_and_size_bound() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let mine = account(&pool).await;
    let serving = Authority::with_context(RuntimeAuthority::serving(pool.clone()));
    let (_, token) = host_credential(&pool, mine.tenant, "current").await;
    let (status, manifest) = call(
        &serving,
        "GET",
        "/api/memory/v1/host/client-bundle",
        &token,
        Some("global_user"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let expected = crate::agent_bundle::manifest();
    assert_eq!(manifest["sha256"], json!(expected.sha256));
    assert_eq!(manifest["max_bytes"], json!(host::MAX_BUNDLE_BYTES));
    assert!(expected.canonical_bytes <= host::MAX_BUNDLE_BYTES);
    assert_eq!(
        manifest["files"].as_array().unwrap().len(),
        crate::agent_bundle::files().len()
    );
    let (status, bundle) = call(
        &serving,
        "GET",
        &format!("/api/memory/v1/host/client-bundle/{}", expected.sha256),
        &token,
        Some("global_user"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bundle["manifest"], manifest);
    assert!(bundle["files"]["host_install.py"].is_string());
    let (status, _) = call(
        &serving,
        "GET",
        "/api/memory/v1/host/client-bundle/00",
        &token,
        Some("global_user"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &serving,
        "GET",
        "/api/memory/v1/host/client-bundle",
        "memhost_unknown",
        Some("global_user"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // The standalone installer accepts exactly this bundle and nothing altered.
    let dir = std::env::temp_dir().join(format!("mem10-bundle-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
    std::fs::write(dir.join("bundle.json"), bundle.to_string()).unwrap();
    let check = std::process::Command::new("python3")
        .arg("-c")
        .arg("import json,sys; sys.path.insert(0,sys.argv[1]); import host_install as h; d=sys.argv[2]; m=json.load(open(d+'/manifest.json')); b=json.load(open(d+'/bundle.json')); h.verify(m,b,m['sha256']); b['files']['host_install.py']+='#'; \ntry:\n    h.verify(m,b)\n    sys.exit(3)\nexcept h.Refused as e:\n    print(e)")
        .arg(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../clients/agent"))
        .arg(&dir)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .output()
        .unwrap();
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&check.stdout).trim(),
        "file_digest_mismatch"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn host_recall_identity_requires_complete_nonconflicting_evidence() {
    let binding = Uuid::new_v4();
    let mut headers = HeaderMap::new();
    let body =
        json!({"method":"tools/call","params":{"name":"recall","arguments":{"query":"synthetic"}}});
    let mut absent = body.clone();
    host::recall_session(&headers, binding, &mut absent).unwrap();
    assert!(absent["params"]["arguments"]["session_id"].is_null());
    headers.insert("x-memory-session-agent", "codex".parse().unwrap());
    assert!(host::recall_session(&headers, binding, &mut body.clone()).is_err());
    headers.insert("x-memory-session-id", "provider-session".parse().unwrap());
    let mut linked = body.clone();
    host::recall_session(&headers, binding, &mut linked).unwrap();
    let id = linked["params"]["arguments"]["session_id"].clone();
    host::recall_session(&headers, binding, &mut linked).unwrap();
    assert_eq!(linked["params"]["arguments"]["session_id"], id);
    assert!(host::recall_session(&headers, Uuid::new_v4(), &mut linked).is_err());
    headers.insert("x-memory-session-agent", "unknown".parse().unwrap());
    assert!(host::recall_session(&headers, binding, &mut body.clone()).is_err());
}

#[tokio::test]
async fn both_hosts_confirm_both_scope_results_over_http() {
    let (pool, _scratch) = crate::db::scratch::ScratchDatabase::migrated("hookconfirmation").await;
    let mine = account(&pool).await;
    let (_, token) = host_credential(&pool, mine.tenant, "current").await;
    let serving = Authority::with_context(RuntimeAuthority::serving(pool.clone()));
    let grant = sqlx::query_scalar(
        "SELECT id FROM memory_facade_grants WHERE binding_id=$1 AND actor_kind='owner'",
    )
    .bind(mine.global)
    .fetch_one(&pool)
    .await
    .unwrap();
    let (scope, fence) = serving.grant_principal(grant).await.unwrap();
    // Exercise the multiline conflict group from standing::delivery::line with
    // real owner certifications, short handles and full receipt identities.
    for content in ["- First rule.\n- Second rule.", "Alternative rule."] {
        let reply = Box::pin(serving.execute(Dispatch {
            contract_version: ADAPTER_VERSION.into(),
            request_id: Uuid::new_v4(),
            scope: scope.clone(),
            fence: fence.clone(),
            method: "POST".into(),
            path: "/api/memory/v1/standing-instructions".into(),
            query: None,
            body: json!({"content":content,"durable_instruction":{"version":1,"key":"fixture",
                "intent":"owner_instruction","reason":"Owner rules.","qualifications":"Only at work."}}),
            idempotency_key: Some(Uuid::new_v4().to_string()),
            expected_revision: None,
            stream_cursor: None,
        }))
        .await
        .unwrap();
        assert_eq!(reply.status, 200);
    }
    sqlx::query("INSERT INTO memory_account_standing_defaults(account_id,enabled,max_bytes) VALUES($1,true,8000)")
        .bind(mine.tenant).execute(&pool).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = serving.router();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let result = tokio::task::spawn_blocking(move || {
        std::process::Command::new("python3")
            .args([
                "-B",
                "-c",
                "from test_events import standing_host_fixture; standing_host_fixture()",
                &mine.project_id,
            ])
            .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../../clients/agent"))
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap())
            .env("TRICKTIC_TEST_URL", url)
            .env("TRICKTIC_TEST_TOKEN", token)
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    server.abort();
    assert!(result.status.success());
    // Each first prompt pairs an empty project leg with two global entries.
    // The unchanged prompt confirms two empty legs without repeating either.
    // A lost start confirms nothing; the prompt after it pairs them again.
    let counts: (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT count(DISTINCT e.id),count(r.confirmed_at),
                count(*) FILTER(WHERE r.binding_id=$1 AND r.emitted_positions=ARRAY[1,2]
                  AND memory_output_items(r)=r.selection AND r.selection->0->>'section'='standing'),
                count(*) FILTER(WHERE r.emitted_positions='{}' AND memory_output_items(r)='[]')
         FROM memory_retrieval_receipts r JOIN memory_recall_events e ON e.id=r.composition_id
         WHERE r.hook AND e.acknowledged_at IS NOT NULL",
    )
    .bind(mine.global)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(counts, (6, 12, 4, 8));
}

// ---- EX-295: the steps of a sign-in ---------------------------------------

const STEPS: [&str; 4] = ["credential", "owner", "link", "principal"];

async fn binding(a: &Authority, token: &str, scope: &str) -> StatusCode {
    call(a, "GET", "/api/memory/v1/binding", token, Some(scope), None)
        .await
        .0
}

/// One sign-in during which `sql` ($1 the credential, $2 the binding) runs once,
/// committed, right after the step `at`.
pub(super) async fn signing_in<T>(
    pool: &sqlx::PgPool,
    ids: (Uuid, Uuid),
    at: &'static str,
    sql: &'static str,
    request: impl std::future::Future<Output = T>,
) -> T {
    let pool = pool.clone();
    let hook: host::Step = std::sync::Arc::new(move |name| {
        let pool = pool.clone();
        Box::pin(async move {
            if name == at {
                sqlx::query(sql)
                    .bind(ids.0)
                    .bind(ids.1)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
        })
    });
    host::STEP.scope(hook, request).await
}

#[tokio::test]
async fn a_revocation_between_two_steps_of_a_sign_in_is_noticed() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let serving = Authority::with_context(RuntimeAuthority::serving(pool.clone()));
    // What is withdrawn, then for a known computer and for its first use: the
    // answers of the sign-in it happens in, for each step, and of the next one.
    // Recorded from the code before the steps shared a connection.
    type Seen = ([u16; 4], [u16; 4]);
    // The two last ones follow from its statements, which are the same ones.
    let cases: [(&str, &str, Seen, Seen); 8] = [
        ("credential", "UPDATE memory_host_credentials SET revoked_at=clock_timestamp() WHERE id=$1 AND $2::uuid IS NOT NULL",
            ([200, 200, 200, 200], [403, 403, 403, 403]),
            ([200, 200, 200, 200], [403, 403, 403, 403]),
        ),
        ("agent grant", "UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE id IN (SELECT grant_id FROM memory_host_grants WHERE host_credential_id=$1) AND binding_id=$2",
            ([403, 403, 403, 404], [403, 403, 403, 403]),
            ([200, 200, 403, 404], [200, 200, 403, 403]),
        ),
        ("owner grant", "UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE $1::uuid IS NOT NULL AND binding_id=$2 AND actor_kind='owner'",
            ([403, 200, 200, 200], [403, 403, 403, 403]),
            ([403, 200, 200, 200], [403, 403, 403, 403]),
        ),
        ("binding", "UPDATE memory_facade_bindings SET revoked_at=clock_timestamp() WHERE $1::uuid IS NOT NULL AND id=$2",
            ([403, 403, 403, 404], [403, 403, 403, 403]),
            ([403, 403, 403, 404], [403, 403, 403, 403]),
        ),
        ("link", "DELETE FROM memory_host_grants WHERE host_credential_id=$1 AND binding_id=$2",
            ([200, 200, 200, 200], [200, 200, 200, 200]),
            ([200, 200, 200, 200], [200, 200, 200, 200]),
        ),
        ("grant and link", "DELETE FROM memory_facade_grants WHERE id IN (SELECT grant_id FROM memory_host_grants WHERE host_credential_id=$1) AND binding_id=$2",
            ([200, 200, 403, 404], [200, 200, 200, 200]),
            ([200, 200, 403, 404], [200, 200, 200, 200]),
        ),
        ("grant runs out", "UPDATE memory_facade_grants SET expires_at=clock_timestamp() WHERE id IN (SELECT grant_id FROM memory_host_grants WHERE host_credential_id=$1) AND binding_id=$2",
            ([403, 403, 403, 404], [403, 403, 403, 403]),
            ([200, 200, 403, 404], [200, 200, 403, 403]),
        ),
        ("account", "UPDATE memory_facade_accounts SET revoked_at=clock_timestamp() WHERE id=(SELECT account_id FROM memory_host_credentials WHERE id=$1) AND $2::uuid IS NOT NULL",
            ([403, 403, 403, 404], [403, 403, 403, 403]),
            ([403, 403, 403, 404], [403, 403, 403, 403]),
        ),
    ];
    for (what, sql, on_known, on_first) in cases {
        for (known, expected) in [(true, on_known), (false, on_first)] {
            let mut during = vec![];
            let mut next = vec![];
            for at in STEPS {
                let mine = account(&pool).await;
                let (id, token) = host_credential(&pool, mine.tenant, "current").await;
                let scope = format!("project:{}", mine.project_id);
                if known {
                    assert_eq!(binding(&serving, &token, &scope).await, StatusCode::OK);
                }
                let ids = (id, mine.project);
                during.push(
                    signing_in(&pool, ids, at, sql, binding(&serving, &token, &scope))
                        .await
                        .as_u16(),
                );
                next.push(binding(&serving, &token, &scope).await.as_u16());
            }
            assert_eq!(
                (during.as_slice(), next.as_slice()),
                (expected.0.as_slice(), expected.1.as_slice()),
                "{what}, known: {known}"
            );
        }
    }
}

#[tokio::test]
async fn two_first_sign_ins_at_one_moment_make_one_link() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let mine = account(&pool).await;
    let (id, token) = host_credential(&pool, mine.tenant, "current").await;
    let serving = Authority::with_context(RuntimeAuthority::serving(pool.clone()));
    let scope = format!("project:{}", mine.project_id);
    let both = std::sync::Arc::new(tokio::sync::Barrier::new(2));
    let hook: host::Step = std::sync::Arc::new(move |name| {
        let both = both.clone();
        Box::pin(async move {
            // Both have looked, and neither found a link: they do collide.
            if name == "unlinked" {
                both.wait().await;
            }
        })
    });
    let (one, two) = tokio::join!(
        host::STEP.scope(hook.clone(), binding(&serving, &token, &scope)),
        host::STEP.scope(hook, binding(&serving, &token, &scope)),
    );
    assert_eq!((one, two), (StatusCode::OK, StatusCode::OK));
    for table in [
        "memory_host_grants WHERE host_credential_id=$1",
        "memory_facade_grants WHERE id IN (SELECT grant_id FROM memory_host_grants WHERE host_credential_id=$1)",
    ] {
        let rows: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 1, "{table}");
    }
}

#[tokio::test]
async fn a_sign_in_gives_its_only_connection_back_clean() {
    let observer = crate::db::test_support::test_pool().await.unwrap();
    // One connection, and without the reset that db.rs runs on each return: the
    // sign-in may not wait for a second one, and between two statements it leaves
    // nothing to clean up. Only a cancel inside BEGIN needs that reset, here as
    // for every `pool.begin()`; the next test holds it.
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with((*observer.connect_options()).clone())
        .await
        .unwrap();
    let mine = account(&observer).await;
    let (_, token) = host_credential(&observer, mine.tenant, "current").await;
    let serving = Authority::with_context(RuntimeAuthority::serving(pool.clone()));
    let scope = format!("project:{}", mine.project_id);
    let clean = || async {
        let mut connection = pool.acquire().await.unwrap();
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *connection)
            .await
            .unwrap();
        let state: String = sqlx::query_scalar("SELECT state FROM pg_stat_activity WHERE pid=$1")
            .bind(pid)
            .fetch_one(&observer)
            .await
            .unwrap();
        assert_eq!(state, "idle");
    };
    // The first use of a repository creates its project on the way.
    let unknown = format!(
        "project:repo-{}",
        &Uuid::new_v4().simple().to_string()[..12]
    );
    for scope in [&scope, &unknown, &scope] {
        assert_eq!(binding(&serving, &token, scope).await, StatusCode::OK);
        clean().await;
    }
    // The two other kinds of credentials: the ADE's service and an agent's own.
    let (service, agent) = (
        format!("s-{}", Uuid::new_v4()),
        format!("a-{}", Uuid::new_v4()),
    );
    sqlx::query("INSERT INTO memory_service_credentials(id,grant_id,token_hash,expires_at) SELECT gen_random_uuid(),id,$2,now()+interval '1 hour' FROM memory_facade_grants WHERE binding_id=$1 AND actor_kind='owner'")
        .bind(mine.project).bind(crate::auth::hash_secret(&service)).execute(&observer).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,token_hash,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'agent',$4,$1,ARRAY['recall'],ARRAY['normal'],false,now()+interval '1 hour')")
        .bind(Uuid::new_v4()).bind(mine.project).bind(Uuid::new_v4()).bind(crate::auth::hash_secret(&agent)).execute(&observer).await.unwrap();
    for (bearer, adapter) in [(&service, true), (&agent, false)] {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            format!("Bearer {bearer}").parse().unwrap(),
        );
        let signed_in = serving.principal(&headers, adapter).await.ok().unwrap();
        assert_eq!(signed_in.scope.binding_id, mine.project);
        clean().await;
        assert!(serving.principal(&headers, !adapter).await.is_err());
        clean().await;
    }
    // Refused.
    assert_ne!(
        binding(&serving, "memhost_unknown", &scope).await,
        StatusCode::OK
    );
    clean().await;
    // Cancelled after each step, for a known computer and on a first use.
    for at in STEPS {
        for known in [true, false] {
            let token = if known {
                token.clone()
            } else {
                host_credential(&observer, mine.tenant, "current").await.1
            };
            let reached = std::sync::Arc::new(tokio::sync::Notify::new());
            let told = reached.clone();
            let hook: host::Step = std::sync::Arc::new(move |name| {
                let told = told.clone();
                Box::pin(async move {
                    if name == at {
                        told.notify_one();
                        std::future::pending::<()>().await;
                    }
                })
            });
            tokio::select! {
                _ = host::STEP.scope(hook, binding(&serving, &token, &scope)) => panic!("not reached: {at}"),
                () = reached.notified() => {}
            }
            clean().await;
            assert_eq!(binding(&serving, &token, &scope).await, StatusCode::OK);
        }
    }
}

/// Cancelled before BEGIN is answered, sqlx does not know yet that a transaction is
/// open and sends no ROLLBACK. The reset of db.rs on the return to the pool ends it.
#[tokio::test]
async fn a_sign_in_cancelled_inside_begin_leaves_no_transaction() {
    let observer = crate::db::test_support::test_pool().await.unwrap();
    let pool = crate::db::test_support::test_pool().await.unwrap();
    loop {
        let mut signin = host::SignIn::new(&pool);
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(signin.connection().await.ok().unwrap())
            .await
            .unwrap();
        let cancelled = {
            let mut begin = Box::pin(signin.begin());
            // Polled once: BEGIN is sent. Its answer is hardly ever there already.
            tokio::select! {
                biased;
                _ = &mut begin => false,
                () = std::future::ready(()) => true,
            }
        };
        while pool.num_idle() < pool.size() as usize {
            tokio::task::yield_now().await;
        }
        let open: Option<bool> =
            sqlx::query_scalar("SELECT xact_start IS NOT NULL FROM pg_stat_activity WHERE pid=$1")
                .bind(pid)
                .fetch_optional(&observer)
                .await
                .unwrap();
        assert_ne!(open, Some(true));
        if cancelled {
            break;
        }
    }
}

/// A revocation that is not committed yet: the sign-in waits for it at its last check
/// and is refused there. Before EX-295 it waited earlier and was refused with 403.
#[tokio::test]
async fn a_sign_in_waits_for_an_open_revocation_and_is_refused() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let mine = account(&pool).await;
    let (id, token) = host_credential(&pool, mine.tenant, "current").await;
    let serving = Authority::with_context(RuntimeAuthority::serving(pool.clone()));
    let scope = format!("project:{}", mine.project_id);
    assert_eq!(binding(&serving, &token, &scope).await, StatusCode::OK);
    let mut revocation = pool.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *revocation)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE id IN (SELECT grant_id FROM memory_host_grants WHERE host_credential_id=$1)")
        .bind(id).execute(&mut *revocation).await.unwrap();
    let sign_in = binding(&serving, &token, &scope);
    let commit = async { revocation.commit().await.unwrap() };
    let (status, ()) = crate::db::scratch::once_waiting(&pool, holder, sign_in, commit).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
