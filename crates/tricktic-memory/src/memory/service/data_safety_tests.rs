//! EX-63: Storage & recovery and Your data through the real routes and the
//! worker's pass, each on its own scratch database. PostgreSQL's client tools
//! run inside the disposable test container when there is one, as the restore
//! rehearsal does; the Nextcloud folder is a fake WebDAV server on loopback.
use super::ade_routes_tests::{owner_with_pool, remember, Owner};
use super::*;
use crate::db::scratch::ScratchDatabase;
use crate::memory::{providers::credentials::Custody, safety::Settings};
use axum::body::Body;
use std::{
    collections::BTreeMap,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tower::ServiceExt;

const PASSWORD: &str = "abcde-fghij-klmno-pqrst-uvwxy";

pub(super) struct Site {
    pub(super) o: Owner,
    pub(super) scratch: ScratchDatabase,
    pub(super) directory: PathBuf,
    pub(super) settings: Settings,
}
impl Drop for Site {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
        if let Some(tools) = &self.settings.tools {
            let _ = std::fs::remove_dir_all(tools);
        }
    }
}

/// PostgreSQL tools of the scratch server itself, as the rehearsal uses.
fn tools() -> Option<PathBuf> {
    let container = std::env::var("TRICKTIC_TEST_CONTAINER").ok()?;
    assert!(container.starts_with("tricktic-mem-test-"));
    let directory = std::env::temp_dir().join(format!("mem63-tools-{}", Uuid::new_v4().simple()));
    std::fs::create_dir(&directory).unwrap();
    for tool in ["pg_dump", "pg_restore"] {
        let path = directory.join(tool);
        std::fs::write(
            &path,
            format!("#!/bin/sh\nexec docker exec -i -e PGHOST=127.0.0.1 -e PGPORT=5432 -e PGDATABASE -e PGUSER -e PGPASSWORD -e PGOPTIONS \"$TRICKTIC_TEST_CONTAINER\" {tool} \"$@\"\n"),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    Some(directory)
}

pub(super) async fn site() -> Site {
    let (pool, scratch) = ScratchDatabase::migrated("safety").await;
    let mut o = owner_with_pool(pool, "project").await;
    let directory = std::env::temp_dir().join(format!("mem63-backups-{}", Uuid::new_v4().simple()));
    let settings = Settings {
        directory: directory.clone(),
        database_url: Some(scratch.url().to_owned()),
        restore_url: Some(scratch.url().to_owned()),
        tools: tools(),
        custody: Some(Arc::new(Custody::fixture())),
        loopback_http: true,
    };
    o.authority = o.authority.clone().with_safety(settings.clone());
    Site {
        o,
        scratch,
        directory,
        settings,
    }
}

impl Site {
    /// One adapter dispatch with an `If-Match` revision; the whole reply.
    pub(super) async fn reply(
        &self,
        method: &str,
        path: &str,
        query: Option<&str>,
        body: Value,
        revision: Option<&str>,
    ) -> (StatusCode, Value) {
        let response = super::tests::request(
            &self.o.authority,
            "/api/v1/memory/ade/dispatch",
            &self.o.ade,
            json!(Dispatch {
                contract_version: ADAPTER_VERSION.into(),
                request_id: Uuid::new_v4(),
                scope: self.o.scope.clone(),
                fence: self.fence().await,
                method: method.into(),
                path: path.into(),
                query: query.map(str::to_owned),
                body,
                idempotency_key: Some(Uuid::new_v4().to_string()),
                expected_revision: revision.map(|r| format!("\"{r}\"")),
                stream_cursor: None,
            }),
        )
        .await;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 24)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }
    pub(super) async fn call(
        &self,
        method: &str,
        path: &str,
        body: Value,
        revision: Option<&str>,
    ) -> (StatusCode, Value) {
        let (status, reply) = self.reply(method, path, None, body, revision).await;
        if status == StatusCode::OK {
            (
                StatusCode::from_u16(reply["status"].as_u64().unwrap() as u16).unwrap(),
                reply["body"].clone(),
            )
        } else {
            (status, reply)
        }
    }
    /// The current fence: an erase advances it.
    pub(super) async fn fence(&self) -> Fence {
        let grant: Uuid = sqlx::query_scalar(
            "SELECT id FROM memory_facade_grants WHERE binding_id=$1 AND actor_kind='owner'",
        )
        .bind(self.o.scope.binding_id)
        .fetch_one(&self.o.pool)
        .await
        .unwrap();
        self.o.authority.grant_principal(grant).await.unwrap().1
    }
    /// The worker's data-safety pass until it finds nothing to do.
    pub(super) async fn work(&self, settings: &Settings) {
        let context = RuntimeAuthority::serving(self.o.pool.clone());
        for _ in 0..20 {
            if !safety_due(&context, std::sync::Arc::new(settings.clone())).await {
                return;
            }
        }
        panic!("data safety work did not settle");
    }
    pub(super) async fn save(&self, revision: i64, configuration: Value) -> (StatusCode, Value) {
        self.call(
            "PUT",
            "/api/v1/operations/backups/config",
            configuration,
            Some(&revision.to_string()),
        )
        .await
    }
    pub(super) async fn history(&self) -> Vec<Value> {
        let (status, body) = self
            .call("GET", "/api/v1/operations/backups", Value::Null, None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["items"].as_array().unwrap().clone()
    }
}

pub(super) fn configuration(nextcloud: Value) -> Value {
    json!({"enabled": false, "backup_kind": "database", "interval_seconds": 7200,
        "retention_count": 3, "verify_restore": true, "nextcloud": nextcloud})
}

#[tokio::test]
async fn backup_routes_answer_the_screen_and_keep_revisions() {
    let s = site().await;
    let operations = s.o.negotiate().await.operations;
    for op in [
        "GET /api/v1/operations/backups",
        "POST /api/v1/operations/backups",
        "GET /api/v1/operations/backups/config",
        "PUT /api/v1/operations/backups/config",
        "POST /api/v1/operations/backups/run",
        "POST /api/v1/operations/backups/test-connection",
        "POST /api/v1/operations/backups/{backup_id}/restore-verified",
        "POST /api/memory/v1/data/previews",
        "POST /api/memory/v1/data/exports",
        "POST /api/memory/v1/data/erasures",
        "GET /api/memory/v1/data/jobs",
        "GET /api/memory/v1/data/jobs/{id}",
        "POST /api/memory/v1/data/jobs/{id}/retry",
        "POST /api/memory/v1/data/exports/{id}/download",
        "GET /api/memory/v1/data/downloads/{handle}",
    ] {
        assert!(operations.contains(&op.to_owned()), "{op} is not offered");
    }
    assert!(!operations.contains(&"GET /api/v1/operations/release-readiness".to_owned()));
    assert!(!operations.contains(&"POST /api/v1/operations/retention/run".to_owned()));

    let (status, view) = s
        .call(
            "GET",
            "/api/v1/operations/backups/config",
            Value::Null,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["revision"], 0);
    assert_eq!(view["recovery_scope"], "memory_only");
    assert_eq!(
        view["configuration"],
        configuration(Value::Null)
            .as_object()
            .map(|c| {
                let mut c = c.clone();
                c.insert("interval_seconds".into(), json!(86400));
                c.insert("retention_count".into(), json!(14));
                Value::Object(c)
            })
            .unwrap()
    );
    assert_eq!(
        view["allowed_actions"],
        json!(["save", "run", "test_connection"])
    );
    assert_eq!(view["destination"]["kind"], "local");
    assert!(view["latest_backup"].is_null());

    let (status, saved) = s.save(0, configuration(Value::Null)).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["revision"], 1);
    assert_eq!(saved["configuration"]["retention_count"], 3);
    // A stale draft, a missing revision and an unsupported kind are refused.
    assert_eq!(
        s.save(0, configuration(Value::Null)).await.0,
        StatusCode::CONFLICT
    );
    let (status, _) = s
        .call(
            "PUT",
            "/api/v1/operations/backups/config",
            configuration(Value::Null),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::PRECONDITION_REQUIRED);
    let mut full = configuration(Value::Null);
    full["backup_kind"] = json!("full");
    let (status, refused) = s.save(1, full).await;
    assert_eq!(
        (status, refused["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("backup_kind_unsupported"))
    );
    let mut short = configuration(Value::Null);
    short["interval_seconds"] = json!(60);
    assert_eq!(s.save(1, short).await.0, StatusCode::BAD_REQUEST);

    // The local destination is checked now and the result kept.
    let (status, check) = s
        .call(
            "POST",
            "/api/v1/operations/backups/test-connection",
            json!({}),
            Some("1"),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{check}");
    assert_eq!(
        (check["status"].as_str(), check["destination"].as_str()),
        (Some("succeeded"), Some("local"))
    );
    let mode = std::fs::metadata(&s.directory)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o700);
    let (_, view) = s
        .call(
            "GET",
            "/api/v1/operations/backups/config",
            Value::Null,
            None,
        )
        .await;
    assert_eq!(view["latest_connection_check"]["status"], "succeeded");

    // Back up now: one run at a time, asking again returns it.
    let (status, run) = s
        .call(
            "POST",
            "/api/v1/operations/backups/run",
            json!({}),
            Some("1"),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{run}");
    assert_eq!(run["status"], "queued");
    let (_, again) = s
        .call(
            "POST",
            "/api/v1/operations/backups/run",
            json!({}),
            Some("1"),
        )
        .await;
    assert_eq!(again["job_id"], run["job_id"]);
    assert_eq!(
        s.call(
            "POST",
            "/api/v1/operations/backups/run",
            json!({}),
            Some("0")
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let history = s.history().await;
    assert_eq!(history.len(), 1);
    assert_eq!(
        (
            history[0]["status"].as_str(),
            history[0]["trigger"].as_str()
        ),
        (Some("queued"), Some("manual"))
    );
    let id = run["job_id"].as_str().unwrap();
    let (status, _) = s
        .call(
            "POST",
            &format!("/api/v1/operations/backups/{id}/restore-verified"),
            json!({}),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = s
        .call(
            "POST",
            &format!(
                "/api/v1/operations/backups/{}/restore-verified",
                Uuid::new_v4()
            ),
            json!({}),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // A manifest name must be one the script writes.
    let (status, _) = s
        .call(
            "POST",
            "/api/v1/operations/backups",
            json!({"manifest": "../etc/passwd"}),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn the_offsite_password_is_sealed_and_never_returned() {
    let s = site().await;
    let nextcloud = |reference: &str, password: Option<&str>| {
        let mut n = json!({"kind": "nextcloud_webdav", "base_url": "https://cloud.example/remote.php/dav/files/owner",
            "username": "owner", "backup_path": "memory/backups", "credential_secret_ref": reference, "enabled": true});
        if let Some(p) = password {
            n["app_password"] = json!(p);
        }
        n
    };
    let (status, refused) = s.save(0, configuration(nextcloud("unset", None))).await;
    assert_eq!(
        (status, refused["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("credential_required"))
    );
    let (status, saved) = s
        .save(0, configuration(nextcloud("unset", Some(PASSWORD))))
        .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert!(!saved.to_string().contains(PASSWORD));
    assert_eq!(
        saved["configuration"]["nextcloud"]["credential_secret_ref"],
        "sealed-1"
    );
    assert_eq!(saved["destination"]["kind"], "nextcloud_webdav");
    let (stored, sealed): (Value, Vec<u8>) = sqlx::query_as(
        "SELECT nextcloud,credential_sealed FROM memory_backup_settings WHERE tenant_id=$1",
    )
    .bind(s.o.scope.tenant_id)
    .fetch_one(&s.o.pool)
    .await
    .unwrap();
    assert!(!stored.to_string().contains(PASSWORD));
    assert!(!sealed
        .windows(PASSWORD.len())
        .any(|w| w == PASSWORD.as_bytes()));
    // Saving without a new password keeps the sealed one; an unknown reference is refused.
    let (status, kept) = s.save(1, configuration(nextcloud("sealed-1", None))).await;
    assert_eq!(status, StatusCode::OK, "{kept}");
    assert_eq!(
        kept["configuration"]["nextcloud"]["credential_secret_ref"],
        "sealed-1"
    );
    let (status, refused) = s.save(2, configuration(nextcloud("sealed-9", None))).await;
    assert_eq!(
        (status, refused["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("credential_unknown"))
    );
    let mut plain = nextcloud("sealed-1", None);
    plain["base_url"] = json!("http://cloud.example/dav");
    assert_eq!(
        s.save(2, configuration(plain)).await.0,
        StatusCode::BAD_REQUEST
    );
    // Removing the target removes the sealed password with it.
    let (status, _) = s.save(2, configuration(Value::Null)).await;
    assert_eq!(status, StatusCode::OK);
    let gone: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT credential_sealed FROM memory_backup_settings WHERE tenant_id=$1",
    )
    .bind(s.o.scope.tenant_id)
    .fetch_one(&s.o.pool)
    .await
    .unwrap();
    assert!(gone.is_none());
    // The archive is the whole database: it leaves the server only when every
    // account on the install belongs to the same person.
    let other: Uuid =
        sqlx::query_scalar("INSERT INTO users(display_name) VALUES('someone else') RETURNING id")
            .fetch_one(&s.o.pool)
            .await
            .unwrap();
    sqlx::query("INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES($1,$2,$3,'someone-else')")
        .bind(Uuid::new_v4()).bind(other).bind(s.o.scope.authority_id).execute(&s.o.pool).await.unwrap();
    let (status, _) = s
        .save(3, configuration(nextcloud("unset", Some(PASSWORD))))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// A WebDAV folder that keeps what it is sent, for one app password.
#[derive(Clone, Default)]
struct Dav {
    files: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
    folders: Arc<Mutex<Vec<String>>>,
}
async fn dav(
    State(dav): State<Dav>,
    method: Method,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: Bytes,
) -> StatusCode {
    use base64::Engine;
    let expected = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("owner:{PASSWORD}"))
    );
    if headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        != Some(expected.as_str())
    {
        return StatusCode::UNAUTHORIZED;
    }
    let path = uri.path().to_owned();
    let mut files = dav.files.lock().unwrap();
    let mut folders = dav.folders.lock().unwrap();
    match method.as_str() {
        "PROPFIND" if folders.contains(&path) => StatusCode::MULTI_STATUS,
        "PROPFIND" => StatusCode::NOT_FOUND,
        "MKCOL" => {
            folders.push(path);
            StatusCode::CREATED
        }
        "PUT" => {
            files.insert(path, body.to_vec());
            StatusCode::CREATED
        }
        "MOVE" => {
            let to = headers["destination"].to_str().unwrap();
            let to = reqwest::Url::parse(to).unwrap().path().to_owned();
            match files.remove(&path) {
                Some(bytes) => {
                    files.insert(to, bytes);
                    StatusCode::CREATED
                }
                None => StatusCode::NOT_FOUND,
            }
        }
        "DELETE" => {
            files.remove(&path);
            StatusCode::NO_CONTENT
        }
        _ => StatusCode::METHOD_NOT_ALLOWED,
    }
}

#[tokio::test]
async fn the_worker_backs_up_proves_restores_copies_offsite_and_keeps_the_count() {
    let s = site().await;
    remember(
        &s.o,
        "Backup fixture",
        "Synthetic memory kept by a backup",
        json!({}),
    )
    .await;
    let folder = Dav::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = Router::new()
        .fallback(dav)
        .layer(DefaultBodyLimit::disable())
        .with_state(folder.clone());
    tokio::spawn(async move { axum::serve(listener, server).await });
    let mut config = configuration(json!({"kind": "nextcloud_webdav",
        "base_url": format!("http://127.0.0.1:{port}/dav/files/owner"), "username": "owner",
        "backup_path": "memory-backups", "credential_secret_ref": "unset", "enabled": true,
        "app_password": PASSWORD}));
    config["retention_count"] = json!(1);
    let (status, saved) = s.save(0, config).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (status, check) = s
        .call(
            "POST",
            "/api/v1/operations/backups/test-connection",
            json!({}),
            Some("1"),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    // The folder does not exist until the first upload creates it.
    assert_eq!(
        (check["status"].as_str(), check["code"].as_str()),
        (Some("failed"), Some("offsite_path_missing"))
    );

    s.call(
        "POST",
        "/api/v1/operations/backups/run",
        json!({}),
        Some("1"),
    )
    .await;
    s.work(&s.settings).await;
    let first = s.history().await.remove(0);
    assert_eq!(first["status"], "succeeded", "{first}");
    assert!(first["byte_count"].as_i64().unwrap() > 0);
    let digest = first["archive_digest"].as_str().unwrap().to_owned();
    assert_eq!(digest.len(), 64);
    assert_eq!(first["offsite"], true);
    assert_eq!(first["restore_status"], "verified", "{first}");
    assert_eq!(first["verified_archive_digest"], digest.as_str());
    assert_eq!(first["restore_checks"]["method"], "row_counts");
    let stages: BTreeMap<String, String> = first["stages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["stage"].as_str().unwrap().into(),
                s["status"].as_str().unwrap().into(),
            )
        })
        .collect();
    for stage in [
        "local_archive",
        "offsite_copy",
        "retention",
        "restore_proof",
    ] {
        assert_eq!(stages[stage], "succeeded", "{stage}: {first}");
    }
    let archive: String =
        sqlx::query_scalar("SELECT archive_name FROM memory_backup_runs WHERE id=$1::uuid")
            .bind(first["id"].as_str().unwrap())
            .fetch_one(&s.o.pool)
            .await
            .unwrap();
    let local = s.directory.join(&archive);
    assert_eq!(
        std::fs::metadata(&local).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let bytes = std::fs::read(&local).unwrap();
    assert_eq!(crate::memory::safety::sha256_hex(&bytes), digest);
    let remote = format!("/dav/files/owner/memory-backups/{archive}");
    assert_eq!(folder.files.lock().unwrap().get(&remote), Some(&bytes));
    let manifest: Value = serde_json::from_slice(
        &std::fs::read(s.directory.join(archive.replace(".dump", ".json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(
        (
            manifest["sha256"].as_str(),
            manifest["restore_verified"].as_bool()
        ),
        (Some(digest.as_str()), Some(false))
    );
    let (_, view) = s
        .call(
            "GET",
            "/api/v1/operations/backups/config",
            Value::Null,
            None,
        )
        .await;
    assert_eq!(view["latest_proven_restore"]["id"], first["id"]);
    // No proof database is left behind.
    let left: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_database WHERE datname LIKE 'memory_restore_proof_%'",
    )
    .fetch_one(&s.o.pool)
    .await
    .unwrap();
    assert_eq!(left, 0);

    // A second run keeps only one archive: the first goes, here and offsite.
    s.call(
        "POST",
        "/api/v1/operations/backups/run",
        json!({}),
        Some("1"),
    )
    .await;
    s.work(&s.settings).await;
    let history = s.history().await;
    assert_eq!(history[0]["status"], "succeeded");
    assert!(history[1]["retained_until"].is_string(), "{}", history[1]);
    assert_eq!(history[1]["archive_retained"], false);
    assert!(!local.exists());
    assert!(!folder.files.lock().unwrap().contains_key(&remote));
    let (status, _) = s
        .call(
            "POST",
            &format!(
                "/api/v1/operations/backups/{}/restore-verified",
                first["id"].as_str().unwrap()
            ),
            json!({}),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::GONE);

    // Changed bytes are never "restore proven".
    let second: String =
        sqlx::query_scalar("SELECT archive_name FROM memory_backup_runs WHERE id=$1::uuid")
            .bind(history[0]["id"].as_str().unwrap())
            .fetch_one(&s.o.pool)
            .await
            .unwrap();
    let mut bytes = std::fs::read(s.directory.join(&second)).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    std::fs::write(s.directory.join(&second), &bytes).unwrap();
    let (status, _) = s
        .call(
            "POST",
            &format!(
                "/api/v1/operations/backups/{}/restore-verified",
                history[0]["id"].as_str().unwrap()
            ),
            json!({}),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    s.work(&s.settings).await;
    let tampered = s.history().await.remove(0);
    assert_eq!(
        (
            tampered["restore_status"].as_str(),
            tampered["restore_failure_code"].as_str()
        ),
        (Some("failed"), Some("archive_changed"))
    );
    assert!(tampered["verified_archive_digest"].is_null());
    assert!(tampered["restore_verified_at"].is_null());
}

#[tokio::test]
async fn a_failed_backup_is_recorded_and_the_schedule_runs_by_itself() {
    let s = site().await;
    let broken = Settings {
        database_url: Some("postgres://nobody:nothing@127.0.0.1:1/none".into()),
        ..s.settings.clone()
    };
    let mut config = configuration(Value::Null);
    config["enabled"] = json!(true);
    let (status, _) = s.save(0, config).await;
    assert_eq!(status, StatusCode::OK);
    s.work(&broken).await;
    let history = s.history().await;
    assert_eq!(history.len(), 1, "one scheduled run per interval");
    assert_eq!(history[0]["trigger"], "schedule");
    assert_eq!(history[0]["status"], "failed");
    assert_eq!(history[0]["failure_code"], "backup_database_unavailable");
    assert_eq!(history[0]["stages"][0]["status"], "failed");
    // Not due again inside the interval.
    s.work(&broken).await;
    assert_eq!(s.history().await.len(), 1);
}

/// EX-301: a deadlock while the worker fences an erase does not fail the job.
#[tokio::test]
async fn an_erase_survives_a_deadlock_while_it_is_fenced() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let s = site().await;
    let id = remember(&s.o, "Erased memory", "Synthetic content", json!({})).await;
    sqlx::raw_sql("CREATE SEQUENCE fences_written;
        CREATE FUNCTION synthetic_deadlock() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
         IF nextval('fences_written')=1 THEN RAISE EXCEPTION 'synthetic' USING ERRCODE='40P01'; END IF;
         RETURN NULL; END $$;
        CREATE TRIGGER synthetic_deadlock AFTER INSERT ON memory_item_erasure_fences FOR EACH ROW EXECUTE FUNCTION synthetic_deadlock();")
        .execute(&s.o.pool).await.unwrap();
    let selector = json!({"kind": "item", "ids": [id]});
    let (status, preview) = s
        .call(
            "POST",
            "/api/memory/v1/data/previews",
            json!({"operation": "erase", "selector": selector}),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let digest = preview["digest"].as_str().unwrap();
    let (status, job) = s
        .call(
            "POST",
            "/api/memory/v1/data/erasures",
            json!({"preview_id": preview["id"], "expected_revision": 1, "digest": digest,
                "confirmation": "ERASE"}),
            Some("1"),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{job}");
    s.work(&s.settings).await;
    let state: (String, i32) = sqlx::query_as(
        "SELECT state,cardinality(fence_jobs) FROM memory_data_jobs WHERE operation='erase'",
    )
    .fetch_one(&s.o.pool)
    .await
    .unwrap();
    assert_eq!(state, ("completed".into(), 1));
}

#[tokio::test]
async fn export_and_erase_follow_a_reviewed_preview() {
    let s = site().await;
    let kept = remember(
        &s.o,
        "Kept memory",
        "Unrelated memory that stays",
        json!({}),
    )
    .await;
    let erased = remember(
        &s.o,
        "Erased memory",
        "Synthetic secret-free content to erase",
        json!({}),
    )
    .await;
    let edit = json!({"operation": "edit", "expected_revision": 1, "title": "Erased memory",
        "content": "Synthetic content, second version", "summary": "", "confidence": "confirmed",
        "sensitivity": "normal", "tags": []});
    let (status, edited) = s
        .call(
            "PATCH",
            &format!("/api/v1/memory/items/{erased}"),
            edit,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{edited}");

    // Preview: every family counted, a digest, an expiry, what happens elsewhere.
    let selector = json!({"kind": "scope", "ids": []});
    let (status, preview) = s
        .call(
            "POST",
            "/api/memory/v1/data/previews",
            json!({"operation": "export", "selector": selector}),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let count = |p: &Value, family: &str| {
        p["families"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["family"] == family)
            .unwrap()["count"]
            .as_i64()
            .unwrap()
    };
    assert_eq!(count(&preview, "memories"), 2);
    assert_eq!(count(&preview, "history_versions"), 1);
    assert!(count(&preview, "sources") >= 2);
    assert!(count(&preview, "review_decisions") >= 2, "{preview}");
    for family in ["graph_entities", "graph_links"] {
        assert_eq!(count(&preview, family), 0);
    }
    assert_eq!(preview["selector"], selector);
    assert_eq!(preview["complete"], true);
    assert_eq!(preview["allowed_actions"], json!(["export"]));
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    assert!((now..=now + 600).contains(&preview["expires_at"].as_i64().unwrap()));
    for field in [
        "shared_records",
        "backup_retention",
        "managed_copies",
        "external_copies",
        "model_artifacts",
    ] {
        assert!(preview[field].is_string(), "{field}");
    }
    let execute = |p: &Value, digest: &str, confirmation: &str| json!({"preview_id": p["id"], "expected_revision": 1, "digest": digest, "confirmation": confirmation});
    let digest = preview["digest"].as_str().unwrap();
    let (status, refused) = s
        .call(
            "POST",
            "/api/memory/v1/data/exports",
            execute(&preview, &"0".repeat(64), "export"),
            Some("1"),
        )
        .await;
    assert_eq!(
        (status, refused["code"].as_str()),
        (StatusCode::CONFLICT, Some("preview_stale"))
    );
    let (status, _) = s
        .call(
            "POST",
            "/api/memory/v1/data/exports",
            execute(&preview, digest, "yes"),
            Some("1"),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, job) = s
        .call(
            "POST",
            "/api/memory/v1/data/exports",
            execute(&preview, digest, "export"),
            Some("1"),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{job}");
    assert_eq!(job["state"], "queued");
    // A preview is used once.
    let (status, _) = s
        .call(
            "POST",
            "/api/memory/v1/data/exports",
            execute(&preview, digest, "export"),
            Some("1"),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    s.work(&s.settings).await;
    let id = job["id"].as_str().unwrap();
    let (_, job) = s
        .call(
            "GET",
            &format!("/api/memory/v1/data/jobs/{id}"),
            Value::Null,
            None,
        )
        .await;
    assert_eq!(job["state"], "completed", "{job}");
    assert_eq!(job["allowed_actions"], json!(["download"]));
    assert!(job["download_expires_at"].as_i64().unwrap() > now + 23 * 3600);
    assert_eq!(job["download_revoked"], false);
    let (status, handle) = s
        .call(
            "POST",
            &format!("/api/memory/v1/data/exports/{id}/download"),
            json!({}),
            Some(&job["revision"].to_string()),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{handle}");
    let handle = handle["handle"].as_str().unwrap().to_owned();
    // The adapter streams the file in pieces; the handle works once.
    let (status, piece) = s
        .reply(
            "GET",
            &format!("/api/memory/v1/data/downloads/{handle}"),
            None,
            Value::Null,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{piece}");
    use base64::Engine;
    let file = base64::engine::general_purpose::STANDARD
        .decode(piece["download"]["data_base64"].as_str().unwrap())
        .unwrap();
    assert!(piece["download"]["next_cursor"].is_null());
    let export: Value = serde_json::from_slice(&file).unwrap();
    assert_eq!(export["format"], "tricktic-memory-export");
    let text = export.to_string();
    assert!(
        text.contains("Synthetic content, second version")
            && text.contains("Unrelated memory that stays")
    );
    assert_eq!(export["memory_versions"].as_array().unwrap().len(), 3);
    for private in ["token_hash", "credential_sealed", "sealed", "capabilities"] {
        assert!(!text.contains(private), "{private}");
    }
    let (status, _) = s
        .call(
            "GET",
            &format!("/api/memory/v1/data/downloads/{handle}"),
            Value::Null,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::GONE);

    // Erase one memory, by its first version's id, with the typed confirmation.
    let selector = json!({"kind": "item", "ids": [erased]});
    let (_, preview) = s
        .call(
            "POST",
            "/api/memory/v1/data/previews",
            json!({"operation": "erase", "selector": selector}),
            None,
        )
        .await;
    assert_eq!(count(&preview, "memories"), 1, "{preview}");
    assert_eq!(count(&preview, "history_versions"), 1);
    assert!(preview["backup_retention"]
        .as_str()
        .unwrap()
        .contains("expire on their own schedule"));
    let digest = preview["digest"].as_str().unwrap();
    assert_eq!(
        s.call(
            "POST",
            "/api/memory/v1/data/erasures",
            execute(&preview, digest, "export"),
            Some("1")
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let (status, job) = s
        .call(
            "POST",
            "/api/memory/v1/data/erasures",
            execute(&preview, digest, "ERASE"),
            Some("1"),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{job}");
    s.work(&s.settings).await;
    let erase = job["id"].as_str().unwrap();
    let (_, job) = s
        .call(
            "GET",
            &format!("/api/memory/v1/data/jobs/{erase}"),
            Value::Null,
            None,
        )
        .await;
    assert_eq!(job["state"], "completed", "{job}");
    for progress in job["progress"].as_array().unwrap() {
        assert_eq!(progress["state"], "completed", "{progress}");
        assert_eq!(progress["completed"], progress["total"], "{progress}");
    }
    let managed = job["progress"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["family"] == "managed_copies")
        .unwrap();
    assert_eq!(managed["total"], 17);
    assert!(job["active_store"]
        .as_str()
        .unwrap()
        .contains("verified absent"));

    // Completeness: no content of the erased memory in any of its rows, the
    // deletion records stay, and the other memory is untouched.
    let lineage: Uuid =
        sqlx::query_scalar("SELECT lineage_id FROM memory_item_versions WHERE id=$1")
            .bind(&erased)
            .fetch_one(&s.o.pool)
            .await
            .unwrap();
    let (versions, with_content): (i64, i64) = sqlx::query_as(
        "SELECT count(*),count(payload) FROM memory_item_versions WHERE lineage_id=$1",
    )
    .bind(lineage)
    .fetch_one(&s.o.pool)
    .await
    .unwrap();
    assert_eq!((versions, with_content), (2, 0));
    let sources: i64 = sqlx::query_scalar("SELECT count(s.payload) FROM memory_item_sources s JOIN memory_item_versions v ON v.tenant_id=s.tenant_id AND v.id=s.item_id WHERE v.lineage_id=$1")
        .bind(lineage).fetch_one(&s.o.pool).await.unwrap();
    assert_eq!(sources, 0);
    let reviews: i64 = sqlx::query_scalar("SELECT count(r.payload) FROM memory_write_reviews r JOIN memory_write_candidates c ON c.id=r.candidate_id WHERE $1=ANY(c.lineages)")
        .bind(lineage).fetch_one(&s.o.pool).await.unwrap();
    assert_eq!(reviews, 0);
    let fences: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_item_erasure_fences WHERE lineage_id=$1")
            .bind(lineage)
            .fetch_one(&s.o.pool)
            .await
            .unwrap();
    assert_eq!(fences, 1);
    let (status, _) = s
        .call(
            "GET",
            &format!("/api/v1/memory/items/{erased}"),
            Value::Null,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = s
        .call(
            "GET",
            &format!("/api/v1/memory/items/{kept}"),
            Value::Null,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    // The export held for this project is revoked and its bytes are gone.
    let (_, export_job) = s
        .call(
            "GET",
            &format!("/api/memory/v1/data/jobs/{id}"),
            Value::Null,
            None,
        )
        .await;
    assert_eq!(export_job["download_revoked"], true);
    assert_eq!(export_job["allowed_actions"], json!([]));
    let (status, refused) = s
        .call(
            "POST",
            &format!("/api/memory/v1/data/exports/{id}/download"),
            json!({}),
            None,
        )
        .await;
    assert_eq!(
        (status, refused["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("download_revoked"))
    );
    let held: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT content FROM memory_data_exports WHERE job_id=$1::uuid")
            .bind(id)
            .fetch_one(&s.o.pool)
            .await
            .unwrap();
    assert!(held.is_none());

    // A finished job does not retry; the list shows both, newest first.
    let (status, _) = s
        .call(
            "POST",
            &format!("/api/memory/v1/data/jobs/{erase}/retry"),
            json!({"expected_revision": job["revision"]}),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (_, jobs) = s
        .call("GET", "/api/memory/v1/data/jobs", Value::Null, None)
        .await;
    let ids: Vec<&str> = jobs["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|j| j["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec![erase, id]);
    let (_, after) = s
        .call(
            "POST",
            "/api/memory/v1/data/previews",
            json!({"operation": "export", "selector": {"kind": "scope", "ids": []}}),
            None,
        )
        .await;
    assert_eq!(count(&after, "memories"), 1);
}

#[tokio::test]
async fn the_signed_in_site_downloads_the_whole_export() {
    let s = site().await;
    remember(
        &s.o,
        "Download fixture",
        "Synthetic memory for a download",
        json!({}),
    )
    .await;
    let (_, preview) = s
        .call(
            "POST",
            "/api/memory/v1/data/previews",
            json!({"operation": "export", "selector": {"kind": "scope", "ids": []}}),
            None,
        )
        .await;
    let (_, job) = s
        .call(
            "POST",
            "/api/memory/v1/data/exports",
            json!({"preview_id": preview["id"], "expected_revision": 1,
            "digest": preview["digest"], "confirmation": "export"}),
            Some("1"),
        )
        .await;
    s.work(&s.settings).await;
    let id = job["id"].as_str().unwrap();
    let (_, job) = s
        .call(
            "GET",
            &format!("/api/memory/v1/data/jobs/{id}"),
            Value::Null,
            None,
        )
        .await;
    let (_, handle) = s
        .call(
            "POST",
            &format!("/api/memory/v1/data/exports/{id}/download"),
            json!({}),
            Some(&job["revision"].to_string()),
        )
        .await;
    let response = data::download(
        &s.o.authority,
        s.o.scope.clone(),
        s.fence().await,
        &format!("/data/downloads/{}", handle["handle"].as_str().unwrap()),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "application/octet-stream"
    );
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 24)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&bytes).contains("Synthetic memory for a download"));
    let _ = &s.scratch;
}

#[tokio::test]
async fn an_agent_never_reaches_backups_or_data_controls() {
    let s = site().await;
    let router = s.o.authority.clone().router();
    let agent = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,token_hash,credential_id,capabilities,sensitivities,expires_at) VALUES($1,$2,$3,'agent',$4,$1,ARRAY['recall','memory.export','memory.erase','memory.manage_recovery'],ARRAY['normal'],now()+interval '1 hour')")
        .bind(Uuid::new_v4()).bind(s.o.scope.binding_id).bind(Uuid::new_v4()).bind(crate::auth::hash_secret(&agent))
        .execute(&s.o.pool).await.unwrap();
    for (method, path) in [
        ("GET", "/api/memory/v1/operations/backups/config"),
        ("POST", "/api/memory/v1/operations/backups/run"),
        ("GET", "/api/memory/v1/data/jobs"),
        ("POST", "/api/memory/v1/data/previews"),
    ] {
        let response = router
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method(method)
                    .uri(path)
                    .header(header::AUTHORIZATION, format!("Bearer {agent}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(if method == "GET" {
                        String::new()
                    } else {
                        json!({"operation": "export", "selector": {"kind": "scope", "ids": []}})
                            .to_string()
                    }))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{method} {path}");
    }
}

#[tokio::test]
async fn erase_receipt_reauthorizes_only_deletion_watermark() {
    let s = site().await;
    let fence = s.fence().await;
    sqlx::query("UPDATE memory_item_store_state SET deletion_watermark=deletion_watermark+1 WHERE binding_id=$1")
        .bind(s.o.scope.binding_id).execute(&s.o.pool).await.unwrap();
    assert!(s.o.authority.recheck(&s.o.scope, &fence).await.is_err());
    // A writer already holds the binding lock when the receipt starts. Its
    // committed watermark must be read after waiting, not before the lock.
    let mut erasing = s.o.pool.begin().await.unwrap();
    sqlx::query("UPDATE memory_item_store_state SET deletion_watermark=deletion_watermark+1 WHERE binding_id=$1")
        .bind(s.o.scope.binding_id).execute(&mut *erasing).await.unwrap();
    let pending = super::data::receipt_fence(&s.o.authority, &s.o.scope, &fence);
    tokio::pin!(pending);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut pending)
            .await
            .is_err()
    );
    erasing.commit().await.unwrap();
    assert_eq!(
        pending.await.unwrap().deletion_watermark,
        fence.deletion_watermark + 2
    );
    let current = super::data::receipt_fence(&s.o.authority, &s.o.scope, &fence)
        .await
        .unwrap();
    assert_eq!(current.deletion_watermark, fence.deletion_watermark + 2);
    assert_eq!(current.policy_epochs, fence.policy_epochs);
    sqlx::query("UPDATE memory_item_store_state SET mode='off',policy_epochs=ARRAY[99,1,1] WHERE binding_id=$1")
        .bind(s.o.scope.binding_id).execute(&s.o.pool).await.unwrap();
    assert!(
        super::data::receipt_fence(&s.o.authority, &s.o.scope, &fence)
            .await
            .is_err()
    );
    assert!(super::data::content_free_receipt(
        "POST",
        "/api/memory/v1/data/erasures"
    ));
    for path in [
        "/api/memory/v1/data/previews",
        "/api/memory/v1/data/exports",
        "/api/memory/v1/data/downloads/example",
    ] {
        assert!(!super::data::content_free_receipt("POST", path));
        assert!(!super::data::content_free_receipt("GET", path));
    }
}
