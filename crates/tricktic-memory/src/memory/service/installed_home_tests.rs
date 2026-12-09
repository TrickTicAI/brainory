//! Actual installed Python clients against authenticated ephemeral HTTP and SQL.
//! Only the capture leaf transport is fixture-specific: production coverage stays
//! closed and is asserted separately. No live home, provider or DB is involved.
use super::*;
use crate::memory::{
    capture::Capture,
    clients::{AttestedHome, Fleet},
    domain::{Applicability, Completeness, Source, Version},
    store::items::metrix::{self, GroupReceipt, Manifest, Mapping},
};
use memory_protocol::{
    memory::integration::{AttestedSource, AttestedWorkspace, Observation},
    memory_client::{Action, Command, Home},
};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};
use tower::ServiceExt;

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let path = Path::new("/tmp").join(format!("memory-installed-home-{}", Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        Self(path)
    }
    fn save(&self, name: &str, value: &Value) {
        let path = self.0.join(name);
        fs::write(&path, serde_json::to_vec(value).unwrap()).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    fn read(&self, name: &str) -> Value {
        serde_json::from_slice(&fs::read(self.0.join(name)).unwrap()).unwrap()
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
async fn python(root: &Directory, phase: &str) {
    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let script = repository.join("scripts/tests/fixtures/memory_installed_home.py");
    let directory = root.0.clone();
    let phase = phase.to_owned();
    let output = tokio::time::timeout(
        Duration::from_secs(90),
        tokio::process::Command::new("python3")
            .arg(script)
            .arg(phase)
            .arg(&directory)
            .env("HOME", directory.join("home"))
            .env("PYTHONPATH", repository.join("clients/agent"))
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .env_remove("CODEX_HOME")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("REMOTE_SESSION_MEMORY_CONFIG")
            .env_remove("REMOTE_SESSION_MEMORY_STATE")
            .env_remove("REMOTE_SESSION_INTERNAL_EXECUTION")
            .env_remove("METRIX_INTERNAL_EXECUTION")
            .env_remove("TRICKTIC_MEMORY_INTERNAL_EXECUTION")
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("installed home fixture deadline")
    .unwrap();
    // Only the driver's small static phase report can appear in a failure.
    let report: Value =
        serde_json::from_slice(&output.stdout).unwrap_or(json!({"phase":"invalid_output"}));
    let stage = report["phase"].as_str().unwrap_or("missing_phase");
    assert!(matches!(
        stage,
        "setup" | "install" | "recall" | "capture" | "denials" | "invalid_output" | "missing_phase"
    ));
    let line = report["line"]
        .as_u64()
        .filter(|line| *line < 10_000)
        .unwrap_or(0);
    assert!(
        output.status.success() && report["ok"] == true,
        "installed home fixture failed at {stage}, driver line {line}, components {}",
        report["components"]
    );
}

struct Binding {
    scope: Scope,
    fence: Fence,
    item: String,
    client: Uuid,
    source: Option<Uuid>,
    observation: Option<Uuid>,
    command: Command,
}
struct Installation<'a> {
    home: &'a Home,
    host: Uuid,
    daemon: Uuid,
    origin: &'a str,
    transcript_root: &'a str,
}
async fn imported_binding(
    a: &Authority,
    base: &Scope,
    kind: &str,
    label: &str,
    installation: &Installation<'_>,
    workspace: Option<&Value>,
) -> Binding {
    let Installation {
        home,
        host,
        daemon,
        origin,
        transcript_root,
    } = installation;
    let (host, daemon) = (*host, *daemon);
    let mut scope = base.clone();
    scope.binding_id = Uuid::new_v4();
    scope.actor_id = Uuid::new_v4();
    scope.repository_id = (kind == "project").then(Uuid::new_v4);
    scope.scope_type = kind.into();
    scope.upstream_project_id = if kind == "global_user" {
        scope.upstream_owner_id.clone()
    } else {
        label.into()
    };
    let grant = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,$4,$5)")
        .bind(scope.binding_id).bind(scope.tenant_id).bind(scope.repository_id).bind(&scope.scope_type).bind(&scope.upstream_project_id).execute(&a.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$1,$4,$5,false,clock_timestamp()+interval '1 hour')")
        .bind(grant).bind(scope.binding_id).bind(scope.actor_id).bind(&scope.capabilities).bind(&scope.sensitivities).execute(&a.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode,paused) VALUES($1,true,ARRAY[1,1,1],1,true,'off',true)").bind(scope.binding_id).execute(&a.pool).await.unwrap();
    let mut fence = Fence {
        policy_epochs: vec![1, 1, 1],
        permission_revision: 1,
        deletion_watermark: 0,
        mode: Mode::Off,
        paused: true,
    };
    let mut record = crate::memory::domain::tests::record();
    record.scope_type = scope.scope_type.clone();
    record.scope_id = scope.upstream_project_id.clone();
    record.applicability = scope
        .repository_id
        .map_or(Applicability::OwnerPreference, |repository_id| {
            Applicability::Project { repository_id }
        });
    record.title = format!("Fixture operating preference {label}");
    record.summary = record.title.clone();
    record.content = format!("Fixture operating preference for {label} only.");
    record.provenance_completeness = Completeness::Verified;
    record.policy_epochs = fence.policy_epochs.clone();
    record.sensitivity = "normal".into();
    record.lineage_id = metrix::stable_id("lineage", &scope.upstream_owner_id, &record.id);
    record.aliases[0].object_id = record.id.clone();
    record.extensions.insert(
        "metrix_source_sha256".into(),
        json!(hex::encode(Sha256::digest(label.as_bytes()))),
    );
    let source_id = format!("source-{}", record.id);
    let version = Version {
        record: record.clone(),
        sources: vec![Source {
            id: source_id.clone(),
            incarnation_id: metrix::stable_id("source", &scope.upstream_owner_id, &source_id),
            source_type: "run".into(),
            source_id: format!("synthetic-import-{label}"),
            trust_tier: "owner".into(),
            source_authority: "owner".into(),
            excerpt_ref: Some("Synthetic imported evidence".into()),
            evidence_note: Some("Synthetic preserved provenance".into()),
            metadata: json!({}),
            created_at: "2026-01-01T00:00:00Z".into(),
            extensions: Default::default(),
        }],
        recorded_until: None,
        successor_id: None,
    };
    let raw =
        serde_json::to_string(&json!({"lineage_id":record.lineage_id,"items":[version]})).unwrap();
    let plan = Manifest {
        contract_version: metrix::VERSION.into(),
        source_head: metrix::SOURCE_HEAD.into(),
        source_manifest_sha256: "b".repeat(64),
        snapshot_id: Uuid::new_v4(),
        production_ready: false,
        deletions: vec![],
        mapping: Mapping {
            source_owner: scope.upstream_owner_id.clone(),
            source_scope_type: scope.scope_type.clone(),
            source_scope_id: scope.upstream_project_id.clone(),
            target_tenant: scope.tenant_id,
            target_binding: scope.binding_id,
            target_repository: scope.repository_id,
            policy_epochs: fence.policy_epochs.clone(),
        },
        groups: vec![GroupReceipt {
            lineage_id: record.lineage_id,
            sha256: hex::encode(Sha256::digest(raw.as_bytes())),
            versions: 1,
        }],
    };
    a.store
        .begin_metrix_import(&scope, &fence, &plan)
        .await
        .unwrap();
    for _ in 0..2 {
        a.store
            .import_metrix_group(&scope, &fence, &plan, &raw)
            .await
            .unwrap();
    }
    a.store
        .finish_metrix_import(&scope, &fence, &plan)
        .await
        .unwrap();
    // Only this owned disposable fixture becomes usable by fixture clients.
    fence.policy_epochs[0] += 1;
    fence.mode = Mode::Learn;
    fence.paused = false;
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',paused=false,policy_epochs=$2 WHERE binding_id=$1 AND fixture_only")
        .bind(scope.binding_id).bind(&fence.policy_epochs).execute(&a.pool).await.unwrap();
    let fleet = Fleet::new(a.store.clone());
    let client = fleet
        .enroll(
            &scope,
            &fence,
            AttestedHome {
                host,
                daemon,
                home: (*home).clone(),
                authority_origin: (*origin).into(),
            },
        )
        .await
        .unwrap();
    fleet
        .connection(&scope, &fence, host, daemon, true)
        .await
        .unwrap();
    let command_id = fleet
        .request(
            &scope,
            &fence,
            host,
            Action::Install,
            1,
            "installed-fixture",
        )
        .await
        .unwrap();
    let (source, observation) = if let Some(w) = workspace {
        let observation = Observation {
            id: Uuid::new_v4(),
            repository_id: scope.repository_id.unwrap(),
            workspace_id: Uuid::new_v4(),
            host_id: host,
            commit_oid: Some(w["commit"].as_str().unwrap().into()),
            branch_ref: None,
            dirty: false,
            source_sequence: 1,
        };
        let source = fleet
            .bind_workspace(
                &scope,
                &fence,
                client,
                daemon,
                AttestedWorkspace {
                    root: w["root"].as_str().unwrap().into(),
                    file_id: w["file_id"].as_str().unwrap().into(),
                    provider_session_id: w["session"].as_str().unwrap().into(),
                    transcript_roots: vec![(*transcript_root).into()],
                    source: AttestedSource {
                        session_id: Uuid::new_v4(),
                        observation: observation.clone(),
                        agent: "claude".into(),
                        client_version: 1,
                        run_id: None,
                        incarnation: Uuid::new_v4(),
                        lineage: Uuid::new_v4(),
                        excluded: false,
                        internal: false,
                    },
                },
            )
            .await
            .unwrap();
        (Some(source), Some(observation.id))
    } else {
        (None, None)
    };
    let command = fleet
        .delivery(&scope, &fence, command_id, daemon)
        .await
        .unwrap();
    Binding {
        scope,
        fence,
        item: record.id,
        client,
        source,
        observation,
        command,
    }
}

async fn fixture_capture(
    State(a): State<Authority>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Response, Failure> {
    let p = a.principal(&headers, false).await?;
    if p.credential_class != CredentialClass::Agent {
        return Err(Failure::denied());
    }
    let fixture: bool =
        sqlx::query_scalar("SELECT fixture_only FROM memory_item_store_state WHERE binding_id=$1")
            .bind(p.scope.binding_id)
            .fetch_one(&a.pool)
            .await
            .map_err(|_| Failure::unavailable())?;
    if !fixture {
        return Err(Failure::denied());
    }
    let path = uri
        .path()
        .strip_prefix("/api/memory/v1")
        .ok_or_else(Failure::invalid)?;
    if !matches!(path, "/working-set-handoff" | "/capture/finalize") {
        return Err(Failure::unsupported());
    }
    let reply = Capture::new(a.store.clone())
        .dispatch(Dispatch {
            contract_version: ADAPTER_VERSION.into(),
            request_id: Uuid::new_v4(),
            scope: p.scope.clone(),
            fence: p.fence.clone(),
            method: "POST".into(),
            path: path.into(),
            query: None,
            body,
            idempotency_key: headers
                .get("idempotency-key")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned),
            expected_revision: None,
            stream_cursor: None,
        })
        .await;
    let current = a.principal(&headers, false).await?;
    if !current.same_credential(&p) || current.scope != p.scope || current.fence != p.fence {
        return Err(Failure::changed());
    }
    Ok((
        StatusCode::from_u16(reply.status).map_err(|_| Failure::upstream())?,
        Json(reply.body),
    )
        .into_response())
}

#[tokio::test]
async fn imported_global_and_projects_use_actual_installed_clients_and_isolated_capture_over_http()
{
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let root = Directory::new();
    python(&root, "setup").await;
    let attested = root.read("attestation.json");
    let home: Home = serde_json::from_value(attested["home"].clone()).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (a, mut base, _, _, _) = tests::fixture().await;
    base.capabilities = vec![
        "recall".into(),
        "remember".into(),
        "memory.manage_clients".into(),
        "memory.manage_content".into(),
        "memory.inspect".into(),
        "memory.export".into(),
        "memory.erase".into(),
    ];
    base.read_only = false;
    sqlx::query("UPDATE memory_facade_authorities SET base_url=$2 WHERE id=$1")
        .bind(base.authority_id)
        .bind(&origin)
        .execute(&a.pool)
        .await
        .unwrap();
    let host = Uuid::new_v4();
    let daemon = Uuid::new_v4();
    let transcript = attested["transcript_root"].as_str().unwrap();
    let installation = Installation {
        home: &home,
        host,
        daemon,
        origin: &origin,
        transcript_root: transcript,
    };
    let global = imported_binding(&a, &base, "global_user", "global", &installation, None).await;
    let project_a = imported_binding(
        &a,
        &base,
        "project",
        "project-a",
        &installation,
        Some(&attested["repos"][0]),
    )
    .await;
    let project_b = imported_binding(
        &a,
        &base,
        "project",
        "project-b",
        &installation,
        Some(&attested["repos"][1]),
    )
    .await;
    let mut other = base.clone();
    other.tenant_id = Uuid::new_v4();
    other.upstream_owner_id = format!("fixture-other-{}", Uuid::new_v4());
    let user: Uuid = sqlx::query_scalar(
        "INSERT INTO users(display_name) VALUES('synthetic other owner') RETURNING id",
    )
    .fetch_one(&a.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES($1,$2,$3,$4)").bind(other.tenant_id).bind(user).bind(other.authority_id).bind(&other.upstream_owner_id).execute(&a.pool).await.unwrap();
    let foreign = imported_binding(
        &a,
        &other,
        "global_user",
        "foreign-global",
        &installation,
        None,
    )
    .await;
    let binding_ids = vec![
        global.scope.binding_id,
        project_a.scope.binding_id,
        project_b.scope.binding_id,
    ];
    let fixture_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_item_store_state WHERE binding_id=ANY($1) AND fixture_only",
    )
    .bind(&binding_ids)
    .fetch_one(&a.pool)
    .await
    .unwrap();
    assert_eq!(fixture_count, 3);
    // Boundary is operational and follows the real router. Learning handoffs
    // remain coverage-gated even when the client and fixture source are valid.
    let denied = a.clone().router().oneshot(
        axum::http::Request::builder()
            .method("POST")
            .uri("/api/memory/v1/working-set-handoff")
            .header(header::AUTHORIZATION, format!("Bearer {}", project_a.command.credential.as_ref().unwrap().token))
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-memory-contract", FACADE_VERSION)
            .header("x-memory-binding", project_a.scope.binding_id.to_string())
            .header("idempotency-key", "fixture-coverage-probe")
            .body(axum::body::Body::from(json!({"version":1,"source_id":project_a.source,"admission_id":Uuid::new_v4(),"generation":Uuid::new_v4(),"start":0,"end":1,"phase":"checkpoint","summary":"Synthetic fixture coverage probe","files_touched":[],"commands_run":[],"usage":{},"effort":null}).to_string()))
            .unwrap()
    ).await.unwrap();
    assert_eq!(denied.status(), StatusCode::SERVICE_UNAVAILABLE);
    root.save("input.json",&json!({"commands":[global.command,project_a.command,project_b.command],"foreign_global":foreign.command,"files":crate::agent_bundle::files(),"bindings":binding_ids,"items":[global.item,project_a.item,project_b.item],"sources":[project_a.source,project_b.source],"observations":[project_a.observation,project_b.observation]}));
    let router = Router::new()
        .route("/api/memory/v1/working-set-handoff", post(fixture_capture))
        .route("/api/memory/v1/capture/finalize", post(fixture_capture))
        .with_state(a.clone())
        .fallback_service(a.clone().router());
    struct AbortServer(tokio::task::JoinHandle<()>);
    impl Drop for AbortServer {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let server = AbortServer(tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap()
    }));
    python(&root, "exercise").await;
    drop(server);
    let result = root.read("result.json");
    assert_eq!(result["captures"], 2);
    assert_eq!(result["denied"], 6);
    for receipt in result["receipts"].as_array().unwrap() {
        let id: Uuid = serde_json::from_value(receipt["id"].clone()).unwrap();
        let binding: Uuid = serde_json::from_value(receipt["binding_id"].clone()).unwrap();
        let (actual, selection): (Uuid, Value) = sqlx::query_as(
            "SELECT binding_id,selection FROM memory_retrieval_receipts WHERE id=$1",
        )
        .bind(id)
        .fetch_one(&a.pool)
        .await
        .unwrap();
        assert_eq!(actual, binding);
        let selected: Vec<_> = selection
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["id"].clone())
            .collect();
        assert_eq!(json!(selected), receipt["items"]);
    }
    for (b, report) in [&global, &project_a, &project_b]
        .into_iter()
        .zip(result["reports"].as_array().unwrap())
    {
        Fleet::new(a.store.clone())
            .acknowledge(
                &b.scope,
                &b.fence,
                daemon,
                b.command.request_id,
                serde_json::from_value(report.clone()).unwrap(),
            )
            .await
            .unwrap();
        let imported:bool=sqlx::query_scalar("SELECT completed AND manifest->>'source_head'=$2 FROM memory_metrix_imports WHERE binding_id=$1").bind(b.scope.binding_id).bind(metrix::SOURCE_HEAD).fetch_one(&a.pool).await.unwrap();
        assert!(imported);
        let payload: Value = sqlx::query_scalar(
            "SELECT payload FROM memory_item_versions WHERE binding_id=$1 AND id=$2",
        )
        .bind(b.scope.binding_id)
        .bind(&b.item)
        .fetch_one(&a.pool)
        .await
        .unwrap();
        assert_eq!(payload["scope_type"], b.scope.scope_type);
        assert!(payload["metrix_source_sha256"].is_string());
        let handoffs:i64=sqlx::query_scalar("SELECT count(*) FROM memory_capture_handoffs h JOIN memory_capture_sources s ON s.id=h.source_id WHERE s.binding_id=$1 AND h.payload IS NOT NULL").bind(b.scope.binding_id).fetch_one(&a.pool).await.unwrap();
        assert_eq!(handoffs, if b.source.is_some() { 1 } else { 0 });
        let unchanged:bool=sqlx::query_scalar("SELECT fixture_only AND policy_epochs=$2 FROM memory_item_store_state WHERE binding_id=$1").bind(b.scope.binding_id).bind(&b.fence.policy_epochs).fetch_one(&a.pool).await.unwrap();
        assert!(unchanged);
        if let Some(source) = b.source {
            let actual: Uuid =
                sqlx::query_scalar("SELECT actor_id FROM memory_capture_sources WHERE id=$1")
                    .bind(source)
                    .fetch_one(&a.pool)
                    .await
                    .unwrap();
            let expected:Uuid=sqlx::query_scalar("SELECT g.actor_id FROM memory_clients c JOIN memory_facade_grants g ON g.id=c.credential_id WHERE c.id=$1").bind(b.client).fetch_one(&a.pool).await.unwrap();
            assert_eq!(actual, expected);
            assert_ne!(actual, b.scope.actor_id);
        }
    }
}
