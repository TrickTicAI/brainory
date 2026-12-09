use super::*;
use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
    routing::any,
    Json, Router,
};
use memory_protocol::memory::{Dispatch, ADAPTER_VERSION};
use std::{
    os::unix::fs::{MetadataExt, PermissionsExt},
    process::Stdio,
    sync::Arc,
};

type Context = Arc<(LocalSync, Scope, sqlx::PgPool)>;
async fn handle(
    State(ctx): State<Context>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    bytes: Bytes,
) -> (StatusCode, Json<Value>) {
    if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some("Bearer fixture-client")
        || headers
            .get("x-memory-binding")
            .and_then(|v| v.to_str().ok())
            != Some(ctx.1.binding_id.to_string().as_str())
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"code":"unauthenticated"})),
        );
    }
    let row=sqlx::query("SELECT policy_epochs,permission_revision,deletion_watermark,mode,paused FROM memory_item_store_state WHERE binding_id=$1").bind(ctx.1.binding_id).fetch_one(&ctx.2).await.unwrap();
    let f = Fence {
        policy_epochs: row.try_get("policy_epochs").unwrap(),
        permission_revision: row.try_get("permission_revision").unwrap(),
        deletion_watermark: row.try_get("deletion_watermark").unwrap(),
        paused: row.try_get("paused").unwrap(),
        mode: match row.try_get::<String, _>("mode").unwrap().as_str() {
            "learn" => memory_protocol::memory::Mode::Learn,
            "off" => memory_protocol::memory::Mode::Off,
            _ => memory_protocol::memory::Mode::ReadOnly,
        },
    };
    let reply = ctx
        .0
        .dispatch(Dispatch {
            contract_version: ADAPTER_VERSION.into(),
            request_id: Uuid::new_v4(),
            scope: ctx.1.clone(),
            fence: f,
            method: method.to_string(),
            path: uri.path().into(),
            query: None,
            body: if bytes.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&bytes).unwrap()
            },
            idempotency_key: headers
                .get("idempotency-key")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned),
            expected_revision: None,
            stream_cursor: None,
        })
        .await;
    (
        StatusCode::from_u16(reply.status).unwrap(),
        Json(reply.body),
    )
}
async fn cli(root: &std::path::Path, args: &[&str], confirm: bool) -> Value {
    let root = root.to_path_buf();
    let args = args.iter().map(|v| v.to_string()).collect::<Vec<_>>();
    tokio::task::spawn_blocking(move || {
        use std::io::Write;
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../clients/agent/tricktic-mem");
        let mut child = std::process::Command::new("python3")
            .arg(path)
            .arg("sync-local-memories")
            .args(args)
            .env("REMOTE_SESSION_MEMORY_CONFIG", root.join("client.json"))
            .env(
                "REMOTE_SESSION_LOCAL_MEMORY_CONFIG",
                root.join("client.json"),
            )
            .env("REMOTE_SESSION_LOCAL_MEMORY_STATE", root.join("state"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if confirm {
            child.stdin.as_mut().unwrap().write_all(b"sync\n").unwrap()
        }
        drop(child.stdin.take());
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "isolated CLI failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        // The prompt is intentionally user-facing stdout before the JSON result.
        let output = String::from_utf8(out.stdout).unwrap();
        let line = output.lines().last().unwrap();
        let json_start = line.find('[').unwrap();
        serde_json::from_str(&line[json_start..]).unwrap()
    })
    .await
    .unwrap()
}
#[tokio::test]
async fn actual_cli_dry_run_review_resume_and_delete_use_owned_authority() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let temp = std::env::temp_dir().join(format!("rs-local-cli-{}", Uuid::new_v4()));
    let directory = temp.join(".claude/projects/-fixture/memory");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = directory.join("notes.md");
    std::fs::write(&path, "Initial bounded owner note.").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let info = directory.metadata().unwrap();
    f.local
        .register_attested(
            &f.scope,
            &f.fence,
            AttestedRoot {
                observation: observation(&f),
                directory: directory.to_string_lossy().into(),
                workspace_root: temp.to_string_lossy().into(),
                directory_file_id: format!("{}:{}:{}", info.dev(), info.ino(), info.uid()),
                owner_authorized: true,
            },
        )
        .await
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/api/memory/v1/{*tail}", any(handle))
        .with_state(Arc::new((f.local.clone(), f.scope.clone(), f.pool.clone())));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    std::fs::write(temp.join("client.json"),serde_json::to_vec(&json!({"version":1,"url":format!("http://{address}"),"token":"fixture-client","binding_id":f.scope.binding_id})).unwrap()).unwrap();
    std::fs::set_permissions(
        temp.join("client.json"),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    assert_eq!(
        cli(&temp, &["--all-projects", "--dry-run"], false).await[0]["disposition"],
        "created"
    );
    assert_eq!(versions(&f).await, 0);
    assert_eq!(
        cli(&temp, &["--all-projects", "--review"], true).await[0]["disposition"],
        "created"
    );
    assert_eq!(versions(&f).await, 1);
    assert_eq!(
        cli(&temp, &["--all-projects"], false).await[0]["disposition"],
        "unchanged"
    );
    sqlx::query("UPDATE memory_item_store_state SET paused=true,policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    std::fs::write(&path, "Edited during the paused interval.").unwrap();
    assert_eq!(
        cli(&temp, &["--all-projects"], false).await[0]["disposition"],
        "policy_denied"
    );
    sqlx::query("UPDATE memory_item_store_state SET paused=false,policy_epochs=ARRAY[3,1,1] WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    assert_eq!(
        cli(&temp, &["--all-projects"], false).await[0]["disposition"],
        "review_required"
    );
    assert_eq!(versions(&f).await, 1);
    assert_eq!(
        cli(&temp, &["--all-projects", "--review"], true).await[0]["disposition"],
        "corrected"
    );
    std::fs::remove_file(&path).unwrap();
    assert_eq!(
        cli(&temp, &["--all-projects"], false).await[0]["disposition"],
        "archived"
    );
    server.abort();
    let _ = server.await;
    std::fs::remove_dir_all(temp).unwrap();
}
