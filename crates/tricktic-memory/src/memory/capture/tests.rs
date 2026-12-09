use super::*;
use crate::memory::store::items::{AuthoritySelection, Confirmation};
use memory_protocol::memory::{ActorKind, Dispatch, ADAPTER_VERSION};
use sqlx::PgPool;
struct Fixture {
    pool: PgPool,
    _scratch: crate::db::scratch::ScratchDatabase,
    capture: Capture,
    scope: Scope,
    fence: Fence,
    source: Uuid,
    observation: Observation,
    grant: Uuid,
    generation: Uuid,
}
async fn fixture() -> Fixture {
    let (pool, scratch) = isolated_pool().await;
    sqlx::query("UPDATE memory_usefulness_grading SET enabled=true WHERE singleton")
        .execute(&pool)
        .await
        .unwrap();
    let user: Uuid = sqlx::query_scalar(
        "INSERT INTO users(display_name) VALUES('synthetic item store') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let tenant = Uuid::new_v4();
    let authority = Uuid::new_v4();
    let binding = Uuid::new_v4();
    let actor = Uuid::new_v4();
    let repo = Uuid::new_v4();
    let installation = Uuid::new_v4();
    let grant = Uuid::new_v4();
    let scope = Scope {
        tenant_id: tenant,
        actor_id: actor,
        installation_id: installation,
        authority_id: authority,
        authority_epoch: 1,
        binding_id: binding,
        binding_revision: 1,
        repository_id: Some(repo),
        scope_type: "project".into(),
        upstream_owner_id: "fixture-owner".into(),
        upstream_project_id: "fixture-project".into(),
        actor_kind: ActorKind::Owner,
        grant_revision: 1,
        capabilities: vec![
            "recall".into(),
            "remember".into(),
            "memory.inspect".into(),
            "memory.manage_content".into(),
            "memory.export".into(),
            "memory.erase".into(),
        ],
        sensitivities: vec!["normal".into(), "internal".into()],
        read_only: false,
    };
    sqlx::query("INSERT INTO memory_facade_authorities(id,installation_id,base_url,epoch) VALUES($1,$2,'http://127.0.0.1:1',1)").bind(authority).bind(installation).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES($1,$2,$3,'fixture-owner')").bind(tenant).bind(user).bind(authority).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,'project','fixture-project')").bind(binding).bind(tenant).bind(repo).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$4,$5,$6,false,now()+interval '1 hour')").bind(grant).bind(binding).bind(actor).bind(Uuid::new_v4()).bind(&scope.capabilities).bind(&scope.sensitivities).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode) VALUES($1,true,ARRAY[1,1,1],1,true,'learn')").bind(binding).execute(&pool).await.unwrap();
    let fence = Fence {
        policy_epochs: vec![1, 1, 1],
        permission_revision: 1,
        deletion_watermark: 0,
        mode: Mode::Learn,
        paused: false,
    };
    let store = ItemStore::new(pool.clone(), AuthoritySelection::OwnedFixture);
    let capture = Capture::new(store);
    let observation = Observation {
        id: Uuid::new_v4(),
        repository_id: repo,
        workspace_id: Uuid::new_v4(),
        host_id: Uuid::new_v4(),
        commit_oid: Some("a".repeat(40)),
        branch_ref: None,
        dirty: false,
        source_sequence: 0,
    };
    let source = capture
        .register_attested(
            &scope,
            &fence,
            AttestedSource {
                session_id: Uuid::new_v4(),
                observation: observation.clone(),
                agent: "codex".into(),
                client_version: VERSION,
                run_id: None,
                incarnation: Uuid::new_v4(),
                lineage: Uuid::new_v4(),
                excluded: false,
                internal: false,
            },
        )
        .await
        .unwrap();
    Fixture {
        _scratch: scratch,
        pool,
        capture,
        scope,
        fence,
        source,
        observation,
        grant,
        generation: Uuid::new_v4(),
    }
}
async fn isolated_pool() -> (PgPool, crate::db::scratch::ScratchDatabase) {
    crate::db::scratch::ScratchDatabase::migrated("capture").await
}

impl Fixture {
    async fn boundary(&self, end: i64, uncertain: bool) -> Result<Boundary> {
        self.capture
            .boundary(
                &self.scope,
                &self.fence,
                BoundaryRequest {
                    version: VERSION,
                    source_id: self.source,
                    observation_id: self.observation.id,
                    generation: self.generation,
                    end,
                    uncertain,
                },
            )
            .await
    }
    async fn handoff(&self) -> Handoff {
        self.boundary(0, true).await.unwrap();
        let b = self.boundary(20, false).await.unwrap();
        Handoff {
            version: VERSION,
            admission_id: b.admission_id.unwrap(),
            source_id: self.source,
            generation: self.generation,
            start: b.start,
            end: b.end,
            phase: "checkpoint".into(),
            summary: "Synthetic eligible session evidence".into(),
            files_touched: vec![],
            commands_run: vec![],
            usage: Value::Null,
            effort: Value::Null,
        }
    }
    async fn policy(&mut self, mode: &str) {
        self.fence.policy_epochs[0] += 1;
        self.fence.mode = match mode {
            "off" => Mode::Off,
            "read_only" => Mode::ReadOnly,
            _ => Mode::Learn,
        };
        sqlx::query(
            "UPDATE memory_item_store_state SET policy_epochs=$2,mode=$3 WHERE binding_id=$1",
        )
        .bind(self.scope.binding_id)
        .bind(&self.fence.policy_epochs)
        .bind(mode)
        .execute(&self.pool)
        .await
        .unwrap();
    }
}
#[tokio::test]
async fn causal_ab_capture_persists_only_counters_once_through_finalization() {
    let f = fixture().await;
    let quality = crate::memory::quality::Quality::new(f.capture.store.clone());
    quality
        .causal_ab_settings(&f.scope, &f.fence, Some((true, 0.1)))
        .await
        .unwrap();
    let session: Uuid =
        sqlx::query_scalar("SELECT session_id FROM memory_capture_sources WHERE id=$1")
            .bind(f.source)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    quality
        .causal_ab_session(&f.scope, &f.fence, session)
        .await
        .unwrap();
    let mut h = f.handoff().await;
    h.usage = json!({"usage_total":1234});
    h.effort = json!({"explore_calls":12,"measurement":"cumulative","complete":true});
    f.capture
        .handoff(&f.scope, &f.fence, h.clone())
        .await
        .unwrap();
    f.capture.handoff(&f.scope, &f.fence, h).await.unwrap();
    f.capture
        .finalize(&f.scope, &f.fence, f.source)
        .await
        .unwrap();
    let counts:Vec<(Option<i64>,Option<i64>,bool)>=sqlx::query_as("SELECT tokens,exploration,finished_at IS NOT NULL FROM memory_causal_ab_effort WHERE source_id=$1")
        .bind(f.source).fetch_all(&f.pool).await.unwrap();
    assert_eq!(counts, vec![(Some(1234), Some(12), true)]);
}

#[tokio::test]
async fn capture_roundtrip_deduplicates_hook_and_teardown_and_preserves_attribution() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let h = f.handoff().await;
    let a = f
        .capture
        .handoff(&f.scope, &f.fence, h.clone())
        .await
        .unwrap();
    let b = f.capture.handoff(&f.scope, &f.fence, h).await.unwrap();
    assert_eq!(a.id, b.id);
    assert!(b.replayed);
    let a = f
        .capture
        .finalize(&f.scope, &f.fence, f.source)
        .await
        .unwrap();
    let b = f
        .capture
        .finalize(&f.scope, &f.fence, f.source)
        .await
        .unwrap();
    assert_eq!(a.id, b.id);
    let rows: Vec<Value> = sqlx::query_scalar("SELECT payload FROM memory_capture_handoffs")
        .fetch_all(&f.pool)
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["agent"], "codex");
    assert!(rows[0]["run_id"].is_null());
    assert_eq!(rows[0]["applicability"], "workspace");
    assert_eq!(rows[0]["trust_tier"], "derived_untrusted");
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_write_candidates")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    // Only the finished session (not the checkpoint) waits for extraction, and
    // this client's session keeps its workspace applicability.
    let queued: Vec<(String, String, Value)> =
        sqlx::query_as("SELECT kind,subject,payload FROM memory_learning_queue")
            .fetch_all(&f.pool)
            .await
            .unwrap();
    assert_eq!(
        queued,
        vec![(
            "memory.consolidate".to_string(),
            a.id.to_string(),
            json!({"binding_applicability":false})
        )]
    );
}
#[tokio::test]
async fn capture_pause_off_resume_cannot_backfill_or_replay_old_admission() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let mut f = fixture().await;
    let h = f.handoff().await;
    f.policy("read_only").await;
    assert!(f
        .capture
        .handoff(&f.scope, &f.fence, h.clone())
        .await
        .is_err());
    let b = f.boundary(40, false).await.unwrap();
    assert!(b.admission_id.is_none());
    f.policy("off").await;
    assert!(f.boundary(80, false).await.unwrap().admission_id.is_none());
    f.policy("learn").await;
    assert!(f.boundary(81, false).await.unwrap().admission_id.is_none());
    assert!(f.capture.handoff(&f.scope, &f.fence, h).await.is_err());
    let b = f.boundary(90, false).await.unwrap();
    assert_eq!(b.start, 81);
    assert!(b.admission_id.is_some());
}
#[tokio::test]
async fn capture_erasure_scrubs_all_owned_copies_and_fences_replay() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    use crate::memory::jobs::family::Family;
    let mut f = fixture().await;
    let h = f.handoff().await;
    f.capture
        .handoff(&f.scope, &f.fence, h.clone())
        .await
        .unwrap();
    let p = f
        .capture
        .preview_erasure(&f.scope, &f.fence, f.source)
        .await
        .unwrap();
    let job = Uuid::new_v4();
    f.capture
        .fence_erasure(
            &f.scope,
            &f.fence,
            f.source,
            Confirmation {
                preview_id: p.id,
                digest: p.digest,
            },
            job,
            1,
        )
        .await
        .unwrap();
    f.fence.deletion_watermark = 1;
    assert!(f
        .capture
        .verify_absent(&f.scope, &f.fence, job)
        .await
        .unwrap());
    assert!(f.capture.handoff(&f.scope, &f.fence, h).await.is_err());
    assert!(f.boundary(100, false).await.is_err());
    let p = f
        .capture
        .export_page(&f.scope, &f.fence, None)
        .await
        .unwrap();
    assert!(p["items"][0]["payload"].is_null());
    let mut registry = crate::memory::jobs::family::Registry::default();
    f.capture.register_family(&mut registry).unwrap();
    assert!(registry.require(&[family::FAMILY]).is_ok());
    assert!(registry.require(&["unknown"]).is_err());
}
#[tokio::test]
async fn capture_expired_stale_and_wrong_actor_fail_closed() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let h = f.handoff().await;
    let mut wrong = f.scope.clone();
    wrong.actor_id = Uuid::new_v4();
    assert!(f
        .capture
        .handoff(&wrong, &f.fence, h.clone())
        .await
        .is_err());
    let mut stale = f.fence.clone();
    stale.policy_epochs[0] += 1;
    assert!(f
        .capture
        .handoff(&f.scope, &stale, h.clone())
        .await
        .is_err());
    sqlx::query(
        "UPDATE memory_capture_admissions SET expires_at=clock_timestamp()-interval '1 second'",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    assert!(f.capture.handoff(&f.scope, &f.fence, h).await.is_err());
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(f.grant)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(f.boundary(25, false).await.is_err());
}
#[tokio::test]
async fn capture_excluded_internal_and_forged_workspace_denied() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let h = f.handoff().await;
    for flag in ["internal", "excluded"] {
        sqlx::query(&format!(
            "UPDATE memory_capture_sources SET {flag}=true WHERE id=$1"
        ))
        .bind(f.source)
        .execute(&f.pool)
        .await
        .unwrap();
        assert!(f
            .capture
            .handoff(&f.scope, &f.fence, h.clone())
            .await
            .is_err());
        assert!(f.boundary(30, false).await.unwrap().admission_id.is_none());
        sqlx::query(&format!(
            "UPDATE memory_capture_sources SET {flag}=false WHERE id=$1"
        ))
        .bind(f.source)
        .execute(&f.pool)
        .await
        .unwrap();
    }
    let request = BoundaryRequest {
        version: 1,
        source_id: f.source,
        observation_id: Uuid::new_v4(),
        generation: f.generation,
        end: 40,
        uncertain: false,
    };
    assert!(f
        .capture
        .boundary(&f.scope, &f.fence, request)
        .await
        .is_err());
}
#[tokio::test]
async fn capture_secret_schema_and_span_checks_precede_commit() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let mut h = f.handoff().await;
    h.summary = "password=synthetic-sensitive".into();
    assert_eq!(
        f.capture
            .handoff(&f.scope, &f.fence, h.clone())
            .await
            .unwrap_err(),
        Error::Invalid
    );
    h.summary = "safe synthetic".into();
    h.end += 1;
    assert!(f
        .capture
        .handoff(&f.scope, &f.fence, h.clone())
        .await
        .is_err());
    h.end -= 1;
    h.version = 0;
    assert!(f.capture.handoff(&f.scope, &f.fence, h).await.is_err());
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_capture_handoffs")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}
#[tokio::test]
async fn capture_truncation_disconnect_and_stale_capabilities_exclude_spans() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    f.handoff().await;
    assert_eq!(
        f.capture
            .capabilities(&f.scope, &f.fence, f.source)
            .await
            .unwrap()["state"],
        "verified"
    );
    sqlx::query(
        "UPDATE memory_capture_sources SET last_seen=clock_timestamp()-interval '1 minute'",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    assert_eq!(
        f.capture
            .capabilities(&f.scope, &f.fence, f.source)
            .await
            .unwrap()["state"],
        "stale"
    );
    assert!(f.boundary(40, false).await.unwrap().admission_id.is_none());
    assert!(f.boundary(5, false).await.unwrap().admission_id.is_none());
    assert!(f.boundary(10, true).await.unwrap().admission_id.is_none());
    assert_eq!(f.boundary(12, false).await.unwrap().start, 10);
}
#[tokio::test]
async fn capture_dispatch_run_handoff_and_idempotency_conflict() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let h = f.handoff().await;
    let run = Uuid::new_v4();
    sqlx::query("UPDATE memory_capture_sources SET run_id=$2 WHERE id=$1")
        .bind(f.source)
        .bind(run)
        .execute(&f.pool)
        .await
        .unwrap();
    let r = Dispatch {
        contract_version: ADAPTER_VERSION.into(),
        request_id: Uuid::new_v4(),
        scope: f.scope.clone(),
        fence: f.fence.clone(),
        method: "POST".into(),
        path: "/api/v1/memory/working-set-handoff".into(),
        query: None,
        body: serde_json::to_value(&h).unwrap(),
        idempotency_key: Some("capture-fixture".into()),
        expected_revision: None,
        stream_cursor: None,
    };
    let result = f.capture.dispatch(r).await;
    assert_eq!(result.status, 200);
    assert!(result.receipt_id.is_some());
    let mut changed = h;
    changed.summary = "changed body".into();
    assert_eq!(
        f.capture
            .handoff(&f.scope, &f.fence, changed)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    let payload: Value = sqlx::query_scalar("SELECT payload FROM memory_capture_handoffs LIMIT 1")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(payload["run_id"], run.to_string());
}
#[test]
fn capture_python_client_contracts() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let out = std::process::Command::new("python3")
        .args([
            "-m",
            "unittest",
            "discover",
            "-s",
            "clients/agent",
            "-p",
            "test_*.py",
        ])
        .current_dir(root)
        .output()
        .expect("Python client test suite");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn capture_observations_follow_worktree_revisions_without_promotion() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let mut f = fixture().await;
    let h = f.handoff().await;
    f.capture
        .handoff(&f.scope, &f.fence, h.clone())
        .await
        .unwrap();
    let mut o = f.observation.clone();
    o.id = Uuid::new_v4();
    o.source_sequence += 1;
    o.branch_ref = Some("refs/heads/renamed".into());
    f.capture
        .observe_attested(&f.scope, &f.fence, f.source, o.clone())
        .await
        .unwrap();
    f.observation = o.clone();
    assert!(f.capture.handoff(&f.scope, &f.fence, h).await.is_err());
    assert!(f.boundary(30, false).await.unwrap().admission_id.is_none());
    let stored: Value =
        sqlx::query_scalar("SELECT observation FROM memory_capture_handoffs LIMIT 1")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_ne!(stored["id"], o.id.to_string());
    o.id = Uuid::new_v4();
    o.source_sequence += 1;
    o.workspace_id = Uuid::new_v4();
    assert!(f
        .capture
        .observe_attested(&f.scope, &f.fence, f.source, o)
        .await
        .is_err());
}

#[tokio::test]
async fn capture_source_port_denies_exclusion_and_wrong_workspace() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    use crate::memory::ports::Sources;
    use memory_protocol::memory::jobs::{Purpose, Reference, SourceRef};
    let f = fixture().await;
    let h = f.handoff().await;
    let receipt = f.capture.handoff(&f.scope, &f.fence, h).await.unwrap();
    let (lineage, incarnation): (Uuid, Uuid) =
        sqlx::query_as("SELECT lineage,incarnation FROM memory_capture_sources WHERE id=$1")
            .bind(f.source)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let source = SourceRef {
        family: "capture".into(),
        id: receipt.id.to_string(),
        revision: 1,
        lineage,
        incarnation,
    };
    let mut r = Reference {
        scope: f.scope.clone(),
        fence: f.fence.clone(),
        workspace_id: Some(f.observation.workspace_id),
        observation_id: Some(f.observation.id),
        egress_revision: 0,
        purpose: Purpose::Learning,
        sources: vec![source.clone()],
    };
    let port = worker::CaptureSources;
    let mut tx = f.pool.begin().await.unwrap();
    port.validate(&mut tx, &r, &source).await.unwrap();
    tx.rollback().await.unwrap();
    r.workspace_id = Some(Uuid::new_v4());
    let mut tx = f.pool.begin().await.unwrap();
    assert!(port.validate(&mut tx, &r, &source).await.is_err());
    tx.rollback().await.unwrap();
    sqlx::query("UPDATE memory_capture_sources SET excluded=true WHERE id=$1")
        .bind(f.source)
        .execute(&f.pool)
        .await
        .unwrap();
    r.workspace_id = Some(f.observation.workspace_id);
    let mut tx = f.pool.begin().await.unwrap();
    assert!(port.validate(&mut tx, &r, &source).await.is_err());
}

#[tokio::test]
async fn capture_restrictions_and_credential_rotation_cannot_revive_admissions() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let h = f.handoff().await;
    sqlx::query("UPDATE memory_capture_sources SET excluded=true WHERE id=$1")
        .bind(f.source)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_capture_sources SET excluded=false WHERE id=$1")
        .bind(f.source)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(f.capture.handoff(&f.scope, &f.fence, h).await.is_err());
    let h = f.handoff().await;
    sqlx::query("UPDATE memory_facade_grants SET credential_id=$2 WHERE id=$1")
        .bind(f.grant)
        .bind(Uuid::new_v4())
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(f.capture.handoff(&f.scope, &f.fence, h).await.is_err());
    let mut narrowed = f.scope.clone();
    narrowed.read_only = true;
    sqlx::query("UPDATE memory_facade_grants SET read_only=true WHERE id=$1")
        .bind(f.grant)
        .execute(&f.pool)
        .await
        .unwrap();
    let caps = f
        .capture
        .capabilities(&narrowed, &f.fence, f.source)
        .await
        .unwrap();
    assert_eq!(caps["capture_allowed"], false);
    assert_eq!(caps["recall_allowed"], true);
    narrowed.read_only = false;
    narrowed.capabilities = vec!["recall".into()];
    sqlx::query("UPDATE memory_facade_grants SET read_only=false,capabilities=$2 WHERE id=$1")
        .bind(f.grant)
        .bind(&narrowed.capabilities)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        f.capture
            .capabilities(&narrowed, &f.fence, f.source)
            .await
            .unwrap()["capture_allowed"],
        false
    );
    sqlx::query("UPDATE memory_facade_grants SET capabilities=$2 WHERE id=$1")
        .bind(f.grant)
        .bind(&f.scope.capabilities)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_capture_sources SET client_version=0 WHERE id=$1")
        .bind(f.source)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        f.capture
            .capabilities(&f.scope, &f.fence, f.source)
            .await
            .unwrap()["state"],
        "unsupported"
    );
    assert_eq!(f.boundary(40, false).await.unwrap().reason, "unsupported");
}

#[path = "tests/usefulness.rs"]
mod usefulness;

#[tokio::test]
async fn serving_captures_only_for_an_operator_enabled_real_binding() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let mut f = fixture().await;
    // Imported real bindings arrive closed: not fixture, off, paused.
    sqlx::query("UPDATE memory_item_store_state SET policy_epochs[1]=policy_epochs[1]+1,fixture_only=false,mode='off',paused=true,restore_ready=false WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.policy_epochs[0] += 1;
    let fixture_capture = std::mem::replace(
        &mut f.capture,
        Capture::new(ItemStore::new(f.pool.clone(), AuthoritySelection::Serving)),
    );
    f.fence.mode = Mode::Off;
    f.fence.paused = true;
    assert!(f.boundary(0, true).await.is_err());

    let mode = crate::memory::service::serving::enable(&f.pool, f.scope.binding_id, false)
        .await
        .unwrap();
    assert_eq!(mode, "learn");
    let stale = f.fence.clone();
    f.fence.policy_epochs[0] += 1;
    f.fence.mode = Mode::Learn;
    f.fence.paused = false;
    // A fixture process never admits a real binding, even when enabled.
    assert!(fixture_capture
        .boundary(
            &f.scope,
            &f.fence,
            BoundaryRequest {
                version: VERSION,
                source_id: f.source,
                observation_id: f.observation.id,
                generation: f.generation,
                end: 0,
                uncertain: true,
            },
        )
        .await
        .is_err());
    let h = f.handoff().await;
    let first = f
        .capture
        .handoff(&f.scope, &f.fence, h.clone())
        .await
        .unwrap();
    assert!(!first.replayed);
    assert!(
        f.capture
            .handoff(&f.scope, &f.fence, h)
            .await
            .unwrap()
            .replayed
    );
    f.capture
        .finalize(&f.scope, &f.fence, f.source)
        .await
        .unwrap();
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_capture_handoffs h JOIN memory_capture_sources s ON s.id=h.source_id WHERE s.binding_id=$1 AND h.payload IS NOT NULL")
        .bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
    assert!(stored >= 1);
    // Old Fences and a closed binding are refused.
    assert!(f
        .capture
        .boundary(
            &f.scope,
            &stale,
            BoundaryRequest {
                version: VERSION,
                source_id: f.source,
                observation_id: f.observation.id,
                generation: Uuid::new_v4(),
                end: 0,
                uncertain: true,
            },
        )
        .await
        .is_err());
    crate::memory::service::serving::disable(&f.pool, f.scope.binding_id)
        .await
        .unwrap();
    f.generation = Uuid::new_v4();
    assert!(f.boundary(0, true).await.is_err());
}

#[tokio::test]
async fn recall_identity_capability_is_bound_to_capture_actor_and_binding() {
    let f = fixture().await;
    let policy = f
        .capture
        .capabilities(&f.scope, &f.fence, f.source)
        .await
        .unwrap();
    let native: Uuid =
        sqlx::query_scalar("SELECT session_id FROM memory_capture_sources WHERE id=$1")
            .bind(f.source)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(policy["session_id"], json!(native));
    let other = fixture().await;
    assert!(f
        .capture
        .capabilities(&other.scope, &other.fence, f.source)
        .await
        .is_err());
}
