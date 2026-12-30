//! EX-15: local memory-file sync through a host credential, against a
//! disposable serving process, for one account's project and global bindings.
use super::host_tests::{account, call, host_credential, signing_in};
use super::*;
use crate::memory::domain::Applicability;
use crate::memory::runtime_authority::RuntimeAuthority;

async fn authorize(pool: &sqlx::PgPool, credential: Uuid) {
    sqlx::query(
        "UPDATE memory_host_credentials SET local_sync_authorized_at=clock_timestamp() WHERE id=$1",
    )
    .bind(credential)
    .execute(pool)
    .await
    .unwrap();
}

/// As `memory-provision.py deauthorize-host-local-sync`.
async fn deauthorize(pool: &sqlx::PgPool, credential: Uuid) {
    sqlx::query("UPDATE memory_host_credentials SET local_sync_authorized_at=NULL WHERE id=$1")
        .bind(credential)
        .execute(pool)
        .await
        .unwrap();
}

fn register(dir: &str) -> Value {
    json!({"directory": dir, "workspace_root": "/home/owner/dev/repo", "directory_file_id": "64769:4242:1000"})
}

#[tokio::test]
async fn host_local_sync_needs_owner_authorization_and_stays_in_its_account() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let mine = account(&pool).await;
    let theirs = account(&pool).await;
    let serving = Authority::with_context(RuntimeAuthority::serving(pool.clone()));
    let (credential, token) = host_credential(&pool, mine.tenant, "current").await;
    let project = format!("project:{}", mine.project_id);
    let roots = "/api/memory/v1/host/local-sync/roots";
    let dir = "/home/owner/.claude/projects/-home-owner-dev-repo/memory";

    // Not authorized by the owner: every local-sync operation is refused,
    // while the host's ordinary agent operations still work.
    let (status, _) = call(&serving, "GET", roots, &token, Some(&project), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(
        &serving,
        "POST",
        roots,
        &token,
        Some(&project),
        Some(register(dir)),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(
        &serving,
        "GET",
        "/api/memory/v1/binding",
        &token,
        Some(&project),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    authorize(&pool, credential).await;
    let (status, first) = call(
        &serving,
        "POST",
        roots,
        &token,
        Some(&project),
        Some(register(dir)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["root"]["binding_wide"], true);
    assert_eq!(first["root"]["binding_id"], json!(mine.project));
    // Registering the unchanged directory again is the same root.
    let (_, again) = call(
        &serving,
        "POST",
        roots,
        &token,
        Some(&project),
        Some(register(dir)),
    )
    .await;
    assert_eq!(again["root"]["id"], first["root"]["id"]);
    let (status, listed) = call(&serving, "GET", roots, &token, Some(&project), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["roots"].as_array().unwrap().len(), 1);
    let (status, global) = call(&serving, "GET", roots, &token, Some("global_user"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(global["roots"], json!([]));

    // Another account's project name, and a repository never used, select
    // this account's own project, created on first use (EX-18): none of
    // the other account's roots, nor this project's, are visible there.
    for scope in [
        format!("project:{}", theirs.project_id),
        "project:never-provisioned".into(),
    ] {
        let (status, listed) = call(&serving, "GET", roots, &token, Some(&scope), None).await;
        assert_eq!(status, StatusCode::OK, "{scope}");
        assert_eq!(listed["roots"], json!([]), "{scope}");
    }
    // Their own authorized host does not see this account's roots.
    let (theirs_credential, theirs_token) = host_credential(&pool, theirs.tenant, "current").await;
    authorize(&pool, theirs_credential).await;
    let (status, other) = call(
        &serving,
        "GET",
        roots,
        &theirs_token,
        Some(&format!("project:{}", theirs.project_id)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(other["roots"], json!([]));
    let (status, _) = call(
        &serving,
        "POST",
        "/api/memory/v1/host/local-sync/paths",
        &theirs_token,
        Some(&format!("project:{}", theirs.project_id)),
        Some(json!({"root_id": first["root"]["id"]})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Path guards: relative, traversal and non-memory paths are refused.
    for bad in [
        "relative/memory",
        "/home/owner/../etc/memory",
        "/home//owner",
    ] {
        let (status, _) = call(
            &serving,
            "POST",
            roots,
            &token,
            Some(&project),
            Some(register(bad)),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{bad}");
    }
    let admission = "/api/memory/v1/host/local-sync/admission";
    let root_id = first["root"]["id"].clone();
    for (path, review) in [
        (format!("{dir}/MEMORY.md"), false),
        (format!("{dir}/notes.txt"), false),
        ("/home/owner/elsewhere/notes.md".into(), false),
        // Owner review is not a host operation.
        (format!("{dir}/notes.md"), true),
    ] {
        let (status, _) = call(
            &serving,
            "POST",
            admission,
            &token,
            Some(&project),
            Some(json!({"root_id": root_id, "path": path, "review": review})),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
    }
    let (status, _) = call(
        &serving,
        "POST",
        "/api/memory/v1/host/local-sync/preview",
        &token,
        Some(&project),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, admitted) = call(
        &serving,
        "POST",
        admission,
        &token,
        Some(&project),
        Some(json!({"root_id": root_id, "path": format!("{dir}/notes.md"), "review": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{admitted}");
    // A new file in a live host root needs no review.
    assert_eq!(admitted["disposition"], "admitted", "{admitted}");

    // The ordinary agent grant never gains local sync; the facade's own
    // local-sync routes refuse the host. The local-sync grant has its own actor.
    let (status, _) = call(
        &serving,
        "GET",
        "/api/memory/v1/local-sync/roots",
        &token,
        Some(&project),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let grants: Vec<(String, Vec<String>, String, Uuid)> = sqlx::query_as("SELECT h.purpose,g.capabilities,g.actor_kind,g.actor_id FROM memory_host_grants h JOIN memory_facade_grants g ON g.id=h.grant_id WHERE h.host_credential_id=$1 AND h.binding_id=$2 ORDER BY h.purpose").bind(credential).bind(mine.project).fetch_all(&pool).await.unwrap();
    assert_eq!(grants.len(), 2);
    let (agent, local) = (&grants[0], &grants[1]);
    assert_eq!(
        (agent.0.as_str(), local.0.as_str()),
        ("agent", "local_sync")
    );
    assert!(!agent.1.contains(&"memory.local_sync".to_string()));
    assert_eq!(
        local.1,
        vec!["remember".to_string(), "memory.local_sync".into()]
    );
    assert!(agent.2 == "agent" && local.2 == "agent" && agent.3 != local.3);

    // Withdrawn: refused at once. Authorized again: the same roots.
    deauthorize(&pool, credential).await;
    let (status, _) = call(&serving, "GET", roots, &token, Some(&project), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    authorize(&pool, credential).await;
    let (status, listed) = call(&serving, "GET", roots, &token, Some(&project), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["roots"][0]["id"], root_id);
    // A replaced directory is a new observation: its sources need review.
    let replaced = json!({"directory": dir, "workspace_root": "/home/owner/dev/repo", "directory_file_id": "64769:9999:1000"});
    let (_, moved) = call(
        &serving,
        "POST",
        roots,
        &token,
        Some(&project),
        Some(replaced),
    )
    .await;
    assert_eq!(moved["root"]["id"], root_id);
    let review: bool = sqlx::query_scalar(
        "SELECT bool_and(requires_review) FROM memory_local_sources WHERE root_id=$1",
    )
    .bind(root_id.as_str().unwrap().parse::<Uuid>().unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(review);
    // A revoked host credential stops local sync too.
    sqlx::query("UPDATE memory_host_credentials SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(credential)
        .execute(&pool)
        .await
        .unwrap();
    let (status, _) = call(&serving, "GET", roots, &token, Some(&project), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

fn driver(phase: &str, url: &str, token: &str, home: &std::path::Path, project: &str) -> Value {
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../clients/agent/fixtures/host-driver/local_sync.py");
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

/// The current local-sync twins of one binding: (file name, content, applicability, trust).
async fn twins(pool: &sqlx::PgPool, binding: Uuid) -> Vec<(String, String, Value, String, String)> {
    sqlx::query_as("SELECT regexp_replace(v.payload->'metadata'->'local_sync'->>'local_memory_path','^.*/',''),v.payload->>'content',v.payload->'applicability',v.payload->>'trust_tier',v.payload->>'status' FROM memory_item_versions v WHERE v.binding_id=$1 AND v.is_latest AND v.payload->'metadata' ? 'local_sync' ORDER BY 1")
        .bind(binding)
        .fetch_all(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn host_hook_cli_and_metrix_queue_sync_local_memory_files() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let mine = account(&pool).await;
    let serving = Authority::with_context(RuntimeAuthority::serving(pool.clone()));
    let (credential, token) = host_credential(&pool, mine.tenant, "current").await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = serving.clone().router();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let home = std::env::temp_dir().join(format!("mem15-home-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    let run = |phase: &'static str| {
        let (u, t, h, p) = (
            url.clone(),
            token.clone(),
            home.clone(),
            mine.project_id.clone(),
        );
        tokio::task::spawn_blocking(move || driver(phase, &u, &t, &h, &p))
    };
    let project_scope = Applicability::Project {
        repository_id: sqlx::query_scalar(
            "SELECT repository_id FROM memory_facade_bindings WHERE id=$1",
        )
        .bind(mine.project)
        .fetch_one(&pool)
        .await
        .unwrap(),
    };

    // Before the owner authorizes the host, nothing syncs and nothing is stored.
    let out = run("unauthorized").await.unwrap();
    assert_eq!(out["hook"]["code"], 0, "{out}");
    assert_eq!(
        out["sync"]["out"]["dispositions"],
        json!({"capability_denied": 1}),
        "{out}"
    );
    assert!(twins(&pool, mine.project).await.is_empty());

    authorize(&pool, credential).await;
    let out = run("sync").await.unwrap();
    assert_eq!(out["hook"]["code"], 0, "{out}");
    assert_eq!(out["mode"], "0o644", "group/other write dropped: {out}");
    let dry = &out["dry_run"]["out"];
    assert_eq!(dry["dispositions"]["would_sync"], 5, "{out}");
    assert_eq!(dry["dispositions"]["unmapped_project"], 1, "{out}");
    let all = &out["all"]["out"];
    assert_eq!(out["all"]["code"], 0, "{out}");
    // The hook already synced constraints; the rest now: reference created,
    // the user-type file waits for an owner opt-in, the global file and the
    // never-used repository's file created (its project on first use,
    // EX-18), the removed folder skipped.
    assert_eq!(all["dispositions"]["unchanged"], 1, "{out}");
    assert_eq!(all["dispositions"]["created"], 3, "{out}");
    assert_eq!(all["dispositions"]["skip_user"], 1, "{out}");
    assert!(all["dispositions"]["policy_denied"].is_null(), "{out}");
    assert!(all["dispositions"]["capability_denied"].is_null(), "{out}");
    assert_eq!(all["dispositions"]["unmapped_project"], 1, "{out}");
    assert_eq!(all["scopes"]["global_user"], 1, "{out}");
    assert_eq!(out["again"]["out"]["dispositions"]["unchanged"], 1, "{out}");

    let project = twins(&pool, mine.project).await;
    let names: Vec<&str> = project.iter().map(|t| t.0.as_str()).collect();
    assert_eq!(names, vec!["constraints.md", "reference.md"], "{project:?}");
    for (_, _, applicability, trust, status) in &project {
        assert_eq!(
            *applicability,
            serde_json::to_value(&project_scope).unwrap()
        );
        assert_eq!((trust.as_str(), status.as_str()), ("owner", "active"));
    }
    assert!(project[0].1.contains("Host local fact kappa"));
    let global = twins(&pool, mine.global).await;
    assert_eq!(global.len(), 1, "{global:?}");
    assert_eq!(global[0].0, "preferences.md");
    assert_eq!(
        global[0].2,
        serde_json::to_value(Applicability::OwnerPreference).unwrap()
    );

    let out = run("edit").await.unwrap();
    assert_eq!(out["deleted"]["code"], 0, "{out}");
    assert_eq!(
        out["deleted"]["out"]["dispositions"]["archived"], 1,
        "{out}"
    );
    let project = twins(&pool, mine.project).await;
    assert!(project[0].1.contains("corrected"), "{project:?}");
    assert_eq!(project[1].4, "archived");

    // The Metrix queue's files sync once; the queue stays exactly as it was.
    let out = run("queue").await.unwrap();
    assert_eq!(out["queue_kept"], true, "{out}");
    assert_eq!(out["dry_run"]["out"]["files"], 2, "{out}");
    let synced = &out["synced"]["out"];
    assert_eq!(out["synced"]["code"], 0, "{out}");
    assert_eq!(synced["entries_skipped"], 1, "{out}");
    assert_eq!(synced["dispositions"]["created"], 1, "{out}");
    assert_eq!(synced["dispositions"]["unchanged"], 1, "{out}");
    assert!(twins(&pool, mine.project)
        .await
        .iter()
        .any(|t| t.0 == "queued.md"));

    // A pause is a policy change: edits during it and after it are not
    // imported until an owner reviews the current file.
    sqlx::query("UPDATE memory_item_store_state SET paused=true,policy_epochs[1]=policy_epochs[1]+1 WHERE binding_id=$1").bind(mine.project).execute(&pool).await.unwrap();
    run("paused").await.unwrap();
    sqlx::query("UPDATE memory_item_store_state SET paused=false,policy_epochs[1]=policy_epochs[1]+1 WHERE binding_id=$1").bind(mine.project).execute(&pool).await.unwrap();
    let out = run("resumed").await.unwrap();
    assert_eq!(out["hook"]["code"], 0, "{out}");
    let project = twins(&pool, mine.project).await;
    let constraints = project.iter().find(|t| t.0 == "constraints.md").unwrap();
    assert!(
        constraints.1.contains("corrected") && !constraints.1.contains("paused"),
        "{project:?}"
    );
    let review: bool = sqlx::query_scalar("SELECT requires_review FROM memory_local_sources WHERE binding_id=$1 AND path LIKE '%/constraints.md'").bind(mine.project).fetch_one(&pool).await.unwrap();
    assert!(review);
    // A file first written after the resume syncs.
    assert!(project.iter().any(|t| t.0 == "fresh.md"), "{project:?}");
    assert_eq!(out["status"]["out"]["mode"], "host", "{out}");

    server.abort();
    let _ = std::fs::remove_dir_all(&home);
}

/// EX-295: its sign-in shares one connection too. What is read at the first step
/// holds for this one request; the next one is refused.
#[tokio::test]
async fn a_withdrawal_between_two_steps_of_a_local_sync_sign_in_is_noticed() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let serving = Authority::with_context(RuntimeAuthority::serving(pool.clone()));
    for (what, sql, during) in [
        ("local sync", "UPDATE memory_host_credentials SET local_sync_authorized_at=NULL WHERE id=$1 AND $2::uuid IS NOT NULL", 200),
        ("approval", "UPDATE memory_host_credentials SET approved_at=NULL WHERE id=$1 AND $2::uuid IS NOT NULL", 200),
        ("grant", "UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE id IN (SELECT grant_id FROM memory_host_grants WHERE host_credential_id=$1) AND binding_id=$2", 403),
    ] {
        for at in ["credential", "owner", "link"] {
            let mine = account(&pool).await;
            let (id, token) = host_credential(&pool, mine.tenant, "current").await;
            authorize(&pool, id).await;
            let scope = format!("project:{}", mine.project_id);
            let roots = || async {
                let path = "/api/memory/v1/host/local-sync/roots";
                call(&serving, "GET", path, &token, Some(&scope), None).await.0.as_u16()
            };
            assert_eq!(roots().await, 200);
            let seen = signing_in(&pool, (id, mine.project), at, sql, roots()).await;
            assert_eq!((seen, roots().await), (during, 403), "{what} at {at}");
        }
    }
}
