//! EX-65: capture policy, connected computers and scope promotion, through
//! the service's own dispatch on a disposable database.
use super::ade_routes_tests::{owner, remember, Owner};
use super::*;
use crate::memory::runtime_authority::RuntimeAuthority;

const POLICY: &str = "/api/memory/v1/controls/policy";

/// The owner's current principal on one binding; a policy change moves it.
async fn principal(o: &Owner, binding: Uuid) -> (Scope, Fence) {
    let grant: Uuid = sqlx::query_scalar(
        "SELECT id FROM memory_facade_grants WHERE binding_id=$1 AND actor_kind='owner'",
    )
    .bind(binding)
    .fetch_one(&o.pool)
    .await
    .unwrap();
    o.authority.grant_principal(grant).await.unwrap()
}

async fn call_on(
    o: &Owner,
    binding: Uuid,
    method: &str,
    path: &str,
    query: Option<&str>,
    body: Value,
    key: Option<&str>,
) -> (u16, Value) {
    let (scope, fence) = principal(o, binding).await;
    let reply = o
        .authority
        .execute(Dispatch {
            contract_version: ADAPTER_VERSION.into(),
            request_id: Uuid::new_v4(),
            scope,
            fence,
            method: method.into(),
            path: path.into(),
            query: query.map(str::to_owned),
            body,
            idempotency_key: Some(key.map_or_else(|| Uuid::new_v4().to_string(), str::to_owned)),
            expected_revision: None,
            stream_cursor: None,
        })
        .await;
    match reply {
        Ok(r) => (r.status, r.body),
        Err(f) => (f.status.as_u16(), json!({"code": f.code})),
    }
}

async fn call(
    o: &Owner,
    method: &str,
    path: &str,
    query: Option<&str>,
    body: Value,
) -> (u16, Value) {
    call_on(o, o.scope.binding_id, method, path, query, body, None).await
}

async fn policy(o: &Owner, level: &str) -> Value {
    let (status, body) = call(
        o,
        "GET",
        POLICY,
        Some(&format!("level={level}")),
        Value::Null,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    body
}

async fn put(o: &Owner, body: Value) -> (u16, Value) {
    call(o, "PUT", POLICY, None, body).await
}

async fn state(o: &Owner, binding: Uuid) -> (String, bool, Vec<i64>) {
    sqlx::query_as(
        "SELECT mode,paused,policy_epochs FROM memory_item_store_state WHERE binding_id=$1",
    )
    .bind(binding)
    .fetch_one(&o.pool)
    .await
    .unwrap()
}

/// The owner's own memory (every project) on the same account and actor.
async fn own_memory(o: &Owner) -> Uuid {
    let binding = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,NULL,'global_user',$3)")
        .bind(binding).bind(o.scope.tenant_id).bind(&o.scope.upstream_owner_id).execute(&o.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode,paused) VALUES($1,false,ARRAY[1,1,1],1,false,'off',true)")
        .bind(binding).execute(&o.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$1,$4,ARRAY['normal','internal','sensitive'],false,now()+interval '1 hour')")
        .bind(Uuid::new_v4()).bind(binding).bind(o.scope.actor_id).bind(&o.scope.capabilities).execute(&o.pool).await.unwrap();
    serving::enable(&o.pool, binding, false).await.unwrap();
    binding
}

#[tokio::test]
async fn policy_levels_inherit_and_are_applied_to_the_fence_the_pages_send_back() {
    let o = owner("project").await;
    let b = o.scope.binding_id;
    // Never saved: the project keeps the mode it was provisioned with.
    let project = policy(&o, "project").await;
    assert_eq!(project["contract_version"], "tricktic.memory.controls.v1");
    assert_eq!(project["revision"], 0);
    assert_eq!(project["level"], "project");
    assert_eq!(project["desired"]["mode"], "learn");
    assert_eq!(project["effective"]["mode"], "learn");
    assert_eq!(project["application"], "enforced");
    assert_eq!(project["locked"], false);
    assert_eq!(project["diagnostic_content_consent"], false);

    // Recall only: capture stops at the server, recall keeps working.
    let (status, saved) = put(
        &o,
        json!({"expected_revision": 0, "level": "project", "mode": "read_only", "paused": false}),
    )
    .await;
    assert_eq!(status, 200, "{saved}");
    assert_eq!(saved["revision"], 1);
    assert_eq!(saved["effective"]["mode"], "read_only");
    assert_eq!(saved["application"], "enforced");
    assert_eq!(saved["fence"]["mode"], "read_only");
    let (mode, _, epochs) = state(&o, b).await;
    assert_eq!((mode.as_str(), epochs[1]), ("read_only", 2));
    let (status, refused) = call(
        &o,
        "POST",
        "/api/v1/memory/mcp",
        None,
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "remember", "arguments": {"content": "x"}}}),
    )
    .await;
    assert_eq!(
        (status, refused["code"].as_str()),
        (403, Some("policy_denied"))
    );
    let (status, _) = call(&o, "GET", "/api/v1/memory/items", None, Value::Null).await;
    assert_eq!(status, 200);

    // The account turns memory off: every project follows, and says why.
    let (status, account) = put(
        &o,
        json!({"expected_revision": 0, "level": "account", "mode": "off", "paused": false}),
    )
    .await;
    assert_eq!(status, 200, "{account}");
    assert_eq!(state(&o, b).await.0, "off");
    let project = policy(&o, "project").await;
    assert_eq!(project["desired"]["mode"], "read_only");
    assert_eq!(project["effective"]["mode"], "off");
    assert_eq!(project["inherited"]["mode"], "off");
    assert_eq!(project["inherited"]["from"], "account");
    let (status, refused) = call(
        &o,
        "POST",
        "/api/v1/memory/mcp",
        None,
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "recall", "arguments": {"query": "x"}}}),
    )
    .await;
    assert_eq!(
        (status, refused["code"].as_str()),
        (403, Some("policy_denied")),
        "Off refuses recall"
    );

    // A stale page is told the policy changed; a child cannot loosen the account.
    let (status, stale) = put(
        &o,
        json!({"expected_revision": 0, "level": "account", "mode": "learn", "paused": false}),
    )
    .await;
    assert_eq!(
        (status, stale["code"].as_str()),
        (409, Some("policy_changed"))
    );
    let (status, _) = put(
        &o,
        json!({"expected_revision": 1, "level": "project", "mode": "learn", "paused": false}),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(state(&o, b).await.0, "off");

    // Lifting the account restores the project's own choice.
    let (status, _) = put(
        &o,
        json!({"expected_revision": 1, "level": "account", "mode": "learn", "paused": false}),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(state(&o, b).await.0, "learn");
    for bad in [
        json!({"expected_revision": 2, "level": "account", "mode": "inherit", "paused": false}),
        json!({"expected_revision": 2, "level": "planet", "mode": "learn", "paused": false}),
        json!({"expected_revision": 2, "level": "account", "mode": "learn", "paused": false, "diagnostic_content_consent": true}),
        json!({"expected_revision": 2, "level": "account", "mode": "learn", "paused": false, "surprise": 1}),
    ] {
        assert_eq!(put(&o, bad).await.0, 400);
    }
}

#[tokio::test]
async fn a_pause_with_an_end_lifts_by_itself() {
    let o = owner("project").await;
    let b = o.scope.binding_id;
    let past = time::OffsetDateTime::now_utc() - time::Duration::minutes(1);
    let (status, _) = put(
        &o,
        json!({"expected_revision": 0, "level": "project", "mode": "learn", "paused": true, "paused_until": crate::memory::store::items::formatted(past)}),
    )
    .await;
    assert_eq!(status, 400, "an end in the past is refused");
    let end = time::OffsetDateTime::now_utc() + time::Duration::hours(1);
    let (status, saved) = put(
        &o,
        json!({"expected_revision": 0, "level": "project", "mode": "learn", "paused": true, "paused_until": crate::memory::store::items::formatted(end)}),
    )
    .await;
    assert_eq!(status, 200, "{saved}");
    assert_eq!(saved["effective"]["paused"], true);
    assert!(saved["desired"]["paused_until"].is_string());
    assert!(state(&o, b).await.1);

    // The hour passes: until the worker applies it, the page says pending.
    sqlx::query("UPDATE memory_control_policies SET paused_until=now()-interval '1 second' WHERE binding_id=$1")
        .bind(b).execute(&o.pool).await.unwrap();
    assert_eq!(policy(&o, "project").await["application"], "pending");
    let before = state(&o, b).await.2;
    assert!(
        release_due(&RuntimeAuthority::serving(o.pool.clone()))
            .await
            .unwrap()
            >= 1
    );
    let (_, paused, after) = state(&o, b).await;
    assert!(!paused);
    assert!(after[1] > before[1]);
    let project = policy(&o, "project").await;
    assert_eq!(project["desired"]["paused"], false);
    assert_eq!(project["revision"], 2);
    assert_eq!(project["application"], "enforced");
}

#[tokio::test]
async fn a_session_policy_moves_the_epoch_and_refuses_that_session() {
    let o = owner("project").await;
    let b = o.scope.binding_id;
    let before = state(&o, b).await.2;
    let (status, saved) = call(
        &o,
        "PUT",
        POLICY,
        None,
        json!({"expected_revision": 0, "level": "session", "session_id": "claude-7", "mode": "off", "paused": false}),
    )
    .await;
    assert_eq!(status, 200, "{saved}");
    assert_eq!(saved["session_id"], "claude-7");
    assert_eq!(saved["effective"]["mode"], "off");
    assert_eq!(state(&o, b).await.2[2], before[2] + 1);
    let (_, read) = call(
        &o,
        "GET",
        POLICY,
        Some("level=session&session_id=claude-7"),
        Value::Null,
    )
    .await;
    assert_eq!(read["desired"]["mode"], "off");
    let (scope, _) = principal(&o, b).await;
    assert!(
        controls::session_refuses(&o.pool, &scope, "claude-7", false)
            .await
            .unwrap()
    );
    assert!(
        !controls::session_refuses(&o.pool, &scope, "claude-8", true)
            .await
            .unwrap()
    );
    // A session has no rules of its own, and must be named.
    let (status, _) = call(
        &o,
        "PUT",
        POLICY,
        None,
        json!({"expected_revision": 1, "level": "session", "session_id": "claude-7", "mode": "off", "paused": false, "exclusions": ["*.pem"]}),
    )
    .await;
    assert_eq!(status, 400);
    let (status, _) = call(&o, "GET", POLICY, Some("level=session"), Value::Null).await;
    assert_eq!(status, 400);
}

#[test]
fn never_capture_patterns_become_anchored_expressions() {
    assert_eq!(
        controls::glob_regex("**/.env").unwrap(),
        r"(^|/)(.*/)?\.env$"
    );
    assert_eq!(
        controls::glob_regex("secrets/").unwrap(),
        "(^|/)secrets/.*$"
    );
    assert_eq!(
        controls::glob_regex("/etc/*.conf").unwrap(),
        r"^/etc/[^/]*\.conf$"
    );
    assert_eq!(controls::glob_regex("id_?sa").unwrap(), "(^|/)id_[^/]sa$");
    for bad in ["", " x", "../up", "a/../b", "a\\b", "tab\there"] {
        assert!(controls::glob_regex(bad).is_none(), "{bad}");
    }
}

#[tokio::test]
async fn never_capture_paths_and_processing_locations_are_enforced() {
    let o = owner("project").await;
    let b = o.scope.binding_id;
    let before = state(&o, b).await.2;
    let (status, saved) = put(
        &o,
        json!({"expected_revision": 0, "level": "account", "mode": "learn", "paused": false,
               "exclusions": ["**/.env", "secrets/"], "allowed_processing_locations": ["local"]}),
    )
    .await;
    assert_eq!(status, 200, "{saved}");
    assert_eq!(saved["exclusions"], json!(["**/.env", "secrets/"]));
    assert_eq!(saved["allowed_processing_locations"], json!(["local"]));
    assert!(
        state(&o, b).await.2[0] > before[0],
        "an account rule moves the account epoch"
    );
    let project = policy(&o, "project").await;
    assert_eq!(
        project["inherited_exclusions"],
        json!(["**/.env", "secrets/"])
    );
    assert_eq!(project["inherited_processing_locations"], json!(["local"]));

    // A project adds its own; an existing exact rule keeps working.
    let (status, _) = put(
        &o,
        // Revision 1: the account's first save made the project's own choice a row.
        json!({"expected_revision": 1, "level": "project", "mode": "inherit", "paused": false, "exclusions": ["*.pem"]}),
    )
    .await;
    assert_eq!(status, 200);
    sqlx::query("INSERT INTO memory_document_exclusions(tenant_id,scope_id,source_kind,match_kind,pattern) VALUES($1,$2,'path','exact','notes/private.md')")
        .bind(o.scope.tenant_id).bind(b).execute(&o.pool).await.unwrap();
    let (scope, _) = principal(&o, b).await;
    let mut tx = o.pool.begin().await.unwrap();
    for (paths, excluded) in [
        (vec!["src/.env"], true),
        (vec!["./config/.env"], true),
        (vec!["src\\nested\\.env"], true),
        (vec!["a/secrets/key.txt"], true),
        (vec!["certs/server.pem"], true),
        (vec!["notes/private.md"], true),
        (vec!["src/main.rs", "secretsx/a", ".envrc"], false),
        (vec![], false),
    ] {
        let paths: Vec<String> = paths.into_iter().map(str::to_owned).collect();
        assert_eq!(
            path_excluded(&mut tx, &scope, &paths).await.unwrap(),
            excluded,
            "{paths:?}"
        );
    }
    tx.rollback().await.unwrap();
    let (status, _) = put(
        &o,
        json!({"expected_revision": 1, "level": "account", "mode": "learn", "paused": false, "exclusions": ["../escape"]}),
    )
    .await;
    assert_eq!(status, 400);

    // The project cannot open what the account closed; it can use local models.
    let (status, denied) = put(
        &o,
        json!({"expected_revision": 2, "level": "project", "mode": "inherit", "paused": false, "allowed_processing_locations": ["local", "cloud"]}),
    )
    .await;
    assert_eq!(
        (status, denied["code"].as_str()),
        (403, Some("policy_denied"))
    );
    let (status, saved) = put(
        &o,
        json!({"expected_revision": 2, "level": "project", "mode": "inherit", "paused": false, "allowed_processing_locations": ["local"]}),
    )
    .await;
    assert_eq!(status, 200, "{saved}");
    assert_eq!(saved["allowed_processing_locations"], json!(["local"]));
    let egress: (bool, bool) = sqlx::query_as(
        "SELECT model_allowed,cloud_allowed FROM memory_job_egress WHERE binding_id=$1",
    )
    .bind(b)
    .fetch_one(&o.pool)
    .await
    .unwrap();
    assert_eq!(egress, (true, false));
    // Closing the account to every model closes the project too.
    let (status, _) = put(
        &o,
        json!({"expected_revision": 1, "level": "account", "mode": "learn", "paused": false, "allowed_processing_locations": []}),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        policy(&o, "project").await["allowed_processing_locations"],
        json!([])
    );
}

async fn computer(
    o: &Owner,
    name: &str,
    approved: bool,
    seen_days_ago: Option<i64>,
) -> (Uuid, String) {
    let id = Uuid::new_v4();
    let token = format!("memhost_{}", Uuid::new_v4().simple());
    sqlx::query("INSERT INTO memory_host_credentials(id,account_id,token_hash,expires_at,approved_at,hostname,client_version,agents,report_state,reported_at,last_seen_at) VALUES($1,$2,$3,now()+interval '1 day',CASE WHEN $4 THEN now() END,$5,'abc123',$6,'healthy',now()-make_interval(days=>coalesce($7,30)::int),CASE WHEN $7 IS NOT NULL THEN now()-make_interval(days=>$7::int) END)")
        .bind(id).bind(o.scope.tenant_id).bind(crate::auth::hash_secret(&token)).bind(approved).bind(name)
        .bind(json!({"claude": "healthy", "codex": "unsupported"})).bind(seen_days_ago)
        .execute(&o.pool).await.unwrap();
    (id, token)
}

#[tokio::test]
async fn each_computer_shows_whether_its_agents_own_memory_is_off() {
    let o = owner("project").await;
    let (plain, _) = computer(&o, "plain", true, Some(0)).await;
    let (reported, _) = computer(&o, "reported", true, Some(0)).await;
    // As the install report stores it, plus what an older row could hold.
    sqlx::query("UPDATE memory_host_credentials SET agents=$2 WHERE id=$1")
        .bind(reported)
        .bind(json!({"claude": "healthy", "codex": "healthy",
            "builtin_memory": {"claude": "off", "codex": "on", "muse": "off", "agy": "weird"}}))
        .execute(&o.pool)
        .await
        .unwrap();
    let (status, page) = call(&o, "GET", "/api/memory/v1/hosts", None, Value::Null).await;
    assert_eq!(status, 200, "{page}");
    let row = |id: Uuid| {
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["host"]["id"] == id.to_string())
            .unwrap()
            .clone()
    };
    let r = row(reported);
    assert_eq!(r["builtin_memory"], json!({"claude": "off", "codex": "on"}));
    // The states never turn into an agent of their own.
    assert_eq!(r["agents"], json!(["claude", "codex"]));
    let p = row(plain);
    assert_eq!(p["builtin_memory"], Value::Null);
    assert_eq!(p["agents"], json!(["claude"]));
}

#[tokio::test]
async fn connected_computers_are_listed_approved_and_counted_in_coverage() {
    let o = owner("project").await;
    let b = o.scope.binding_id;
    let (desk, desk_token) = computer(&o, "build-box", true, Some(0)).await;
    let (laptop, laptop_token) = computer(&o, "laptop", false, None).await;
    let (status, page) = call(&o, "GET", "/api/memory/v1/hosts", None, Value::Null).await;
    assert_eq!(status, 200, "{page}");
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    let row = |id: Uuid| {
        items
            .iter()
            .find(|i| i["host"]["id"] == id.to_string())
            .unwrap()
            .clone()
    };
    let d = row(desk);
    assert_eq!(d["host"]["hostname"], "build-box");
    assert_eq!(d["state"], "connected");
    assert_eq!(d["agents"], json!(["claude"]));
    assert_eq!(d["client_version"], "abc123");
    assert_eq!(d["daemon"]["capabilities"], json!([]));
    let l = row(laptop);
    assert_eq!(l["state"], "awaiting_approval");
    assert_eq!(l["allowed_actions"], json!(["approve", "disconnect"]));
    // A computer waiting for approval is no gap: the service refuses it.
    assert_eq!(page["coverage_complete"], true);
    let (scope, fence) = principal(&o, b).await;
    let caps = o
        .authority
        .controls_capabilities(scope.clone(), fence)
        .await
        .unwrap();
    assert_eq!(caps["coverage_complete"], true);
    assert_eq!(caps["coverage"].as_array().unwrap().len(), 1);
    assert_eq!(caps["coverage"][0]["state"], "verified");
    let mut headers = HeaderMap::new();
    headers.insert(
        host::SCOPE_HEADER,
        format!("project:{}", scope.upstream_project_id)
            .parse()
            .unwrap(),
    );
    let refused = o
        .authority
        .host_grant(&crate::auth::hash_secret(&laptop_token), &headers)
        .await
        .unwrap_err();
    assert_eq!(refused.code, "approval_required");
    assert!(o
        .authority
        .host_grant(&crate::auth::hash_secret(&desk_token), &headers)
        .await
        .unwrap()
        .is_some());

    // Paged by id.
    let (_, first) = call(
        &o,
        "GET",
        "/api/memory/v1/hosts",
        Some("limit=1"),
        Value::Null,
    )
    .await;
    assert_eq!(first["items"].as_array().unwrap().len(), 1);
    let cursor = first["next_cursor"].as_str().unwrap().to_owned();
    let (_, second) = call(
        &o,
        "GET",
        "/api/memory/v1/hosts",
        Some(&format!("limit=1&cursor={cursor}")),
        Value::Null,
    )
    .await;
    assert_eq!(second["items"].as_array().unwrap().len(), 1);
    assert!(second["next_cursor"].is_null());
    assert_eq!(
        call(
            &o,
            "GET",
            "/api/memory/v1/hosts",
            Some("limit=500"),
            Value::Null
        )
        .await
        .0,
        400
    );

    // Not heard from for longer than the window: coverage says so, and why.
    sqlx::query("UPDATE memory_host_credentials SET last_seen_at=now()-interval '9 days',reported_at=now()-interval '9 days' WHERE id=$1")
        .bind(desk).execute(&o.pool).await.unwrap();
    let (scope, fence) = principal(&o, b).await;
    let caps = o
        .authority
        .controls_capabilities(scope, fence)
        .await
        .unwrap();
    assert_eq!(caps["coverage_complete"], false);
    assert!(
        caps["reason"].as_str().unwrap().contains("build-box"),
        "{caps}"
    );
    assert_eq!(policy(&o, "project").await["application"], "stale");

    // The owner approves the laptop and disconnects the desk.
    let (status, approved) = call(
        &o,
        "POST",
        &format!("/api/memory/v1/hosts/{laptop}/approve"),
        None,
        json!({}),
    )
    .await;
    assert_eq!(status, 200, "{approved}");
    assert_eq!(approved["item"]["approved"], true);
    let (status, _) = call(
        &o,
        "POST",
        &format!("/api/memory/v1/hosts/{laptop}/approve"),
        None,
        json!({}),
    )
    .await;
    assert_eq!(status, 404, "already approved");
    let (status, _) = call(
        &o,
        "POST",
        &format!("/api/memory/v1/hosts/{desk}/disconnect"),
        None,
        json!({}),
    )
    .await;
    assert_eq!(status, 200);
    let (_, page) = call(&o, "GET", "/api/memory/v1/hosts", None, Value::Null).await;
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["items"][0]["host"]["id"], laptop.to_string());
    assert_eq!(
        call(
            &o,
            "POST",
            &format!("/api/memory/v1/hosts/{}/approve", Uuid::new_v4()),
            None,
            json!({})
        )
        .await
        .0,
        404
    );
    // Another account's computer is not this owner's to approve.
    let other = owner("project").await;
    let (theirs, _) = computer(&other, "theirs", false, None).await;
    assert_eq!(
        call(
            &o,
            "POST",
            &format!("/api/memory/v1/hosts/{theirs}/approve"),
            None,
            json!({})
        )
        .await
        .0,
        404
    );
}

#[tokio::test]
async fn a_project_memory_is_used_in_every_project_with_its_history() {
    let o = owner("project").await;
    let b = o.scope.binding_id;
    let global = own_memory(&o).await;
    let id = remember(
        &o,
        "Staging flag",
        "The deploy script needs the staging flag.",
        json!({}),
    )
    .await;
    let target = json!({"type": "global_user", "id": o.scope.upstream_owner_id});
    let preview_path = format!("/api/memory/v1/items/{id}/scope-preview");
    let promote_path = format!("/api/memory/v1/items/{id}/scope-promotions");
    for (bad, code) in [
        (
            json!({"expected_revision": 1, "target_scope": {"type": "global_user", "id": "someone-else"}}),
            404,
        ),
        (
            json!({"expected_revision": 1, "target_scope": {"type": "planet", "id": "x"}}),
            400,
        ),
        (
            json!({"expected_revision": 1, "target_scope": {"type": "project", "id": o.scope.upstream_project_id}}),
            400,
        ),
        (json!({"expected_revision": 9, "target_scope": target}), 409),
    ] {
        assert_eq!(call(&o, "POST", &preview_path, None, bad).await.0, code);
    }
    let (status, preview) = call(
        &o,
        "POST",
        &preview_path,
        None,
        json!({"expected_revision": 1, "target_scope": target}),
    )
    .await;
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview["expected_revision"], 1);
    assert_eq!(preview["affected_ids"], json!([id]));
    assert_eq!(preview["target_scope"], target);
    assert!(preview["impact"]
        .as_str()
        .unwrap()
        .contains("every project"));
    let confirm = json!({"preview_id": preview["id"], "digest": preview["digest"], "expected_revision": 1, "target_scope": target});
    let mut wrong = confirm.clone();
    wrong["digest"] = json!(Uuid::new_v4());
    assert_eq!(call(&o, "POST", &promote_path, None, wrong).await.0, 409);
    let key = Uuid::new_v4().to_string();
    let (status, promoted) = call_on(
        &o,
        b,
        "POST",
        &promote_path,
        None,
        confirm.clone(),
        Some(&key),
    )
    .await;
    assert_eq!(status, 200, "{promoted}");
    let new = promoted["item"]["id"].as_str().unwrap().to_owned();
    assert_eq!(promoted["item"]["scope"]["type"], "global_user");
    assert_eq!(promoted["item"]["revision"], 2);
    assert_eq!(promoted["item"]["predecessor_id"], id.as_str());
    assert_eq!(promoted["replayed"], false);
    // A lost answer is retried with the same key and gets the same result.
    let (status, again) = call_on(&o, b, "POST", &promote_path, None, confirm, Some(&key)).await;
    assert_eq!(
        (status, again["item"]["id"].as_str()),
        (200, Some(new.as_str()))
    );
    assert_eq!(again["replayed"], true);

    // The project keeps the earlier version as history.
    let (_, old) = call(
        &o,
        "GET",
        &format!("/api/v1/memory/items/{id}"),
        None,
        Value::Null,
    )
    .await;
    assert_eq!(old["item"]["is_latest"], false);
    assert_eq!(old["item"]["superseded_by_id"], new.as_str());
    // In the owner's own memory: same lineage, every source, the same trust.
    let (_, detail) = call_on(
        &o,
        global,
        "GET",
        &format!("/api/v1/memory/items/{new}"),
        None,
        Value::Null,
        None,
    )
    .await;
    assert_eq!(detail["item"]["trust_tier"], old["item"]["trust_tier"]);
    assert_eq!(detail["item"]["lineage_id"], old["item"]["lineage_id"]);
    let kinds: Vec<&str> = detail["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["type"].as_str().unwrap())
        .collect();
    assert!(
        kinds.contains(&"manual") && kinds.contains(&"scope_promotion"),
        "{kinds:?}"
    );
    let (_, history) = call_on(
        &o,
        global,
        "GET",
        &format!("/api/v1/memory/items/{new}/history"),
        None,
        Value::Null,
        None,
    )
    .await;
    let decisions = history["write_decisions"].as_array().unwrap();
    assert!(
        decisions
            .iter()
            .any(|d| d["operation"] == "scope_promotion"),
        "{history}"
    );
    let recorded: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_scope_promotions WHERE tenant_id=$1 AND source_item_id=$2 AND result_item_id=$3 AND target_binding_id=$4")
        .bind(o.scope.tenant_id).bind(&id).bind(&new).bind(global).fetch_one(&o.pool).await.unwrap();
    assert_eq!(recorded, 1);
    // The project's version is history now: there is nothing left to promote.
    assert_eq!(
        call(
            &o,
            "POST",
            &preview_path,
            None,
            json!({"expected_revision": 1, "target_scope": target})
        )
        .await
        .0,
        409
    );
}

#[tokio::test]
async fn a_sensitive_memory_stays_in_its_project_unless_the_policy_allows_it() {
    let o = owner("project").await;
    own_memory(&o).await;
    let id = remember(
        &o,
        "Secret host",
        "The vault runs on the second box.",
        json!({"sensitivity": "sensitive"}),
    )
    .await;
    let target = json!({"type": "global_user", "id": o.scope.upstream_owner_id});
    let path = format!("/api/memory/v1/items/{id}/scope-preview");
    let body = json!({"expected_revision": 1, "target_scope": target});
    let (status, refused) = call(&o, "POST", &path, None, body.clone()).await;
    assert_eq!(
        (status, refused["code"].as_str()),
        (403, Some("policy_denied"))
    );
    // A project cannot allow what its account did not.
    let (status, _) = put(
        &o,
        json!({"expected_revision": 0, "level": "project", "mode": "inherit", "paused": false, "promote_sensitive": true}),
    )
    .await;
    assert_eq!(status, 403);
    let (status, _) = put(
        &o,
        json!({"expected_revision": 0, "level": "account", "mode": "learn", "paused": false, "promote_sensitive": true}),
    )
    .await;
    assert_eq!(status, 200);
    let (status, preview) = call(&o, "POST", &path, None, body).await;
    assert_eq!(status, 200, "{preview}");
}
