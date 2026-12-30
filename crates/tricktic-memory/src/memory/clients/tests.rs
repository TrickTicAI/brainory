use super::*;
use crate::memory::store::items::AuthoritySelection;
use memory_protocol::memory::{ActorKind, Mode};
use sqlx::PgPool;
mod advertised_origin;
mod global_profile;
mod recall_policy;
struct Fixture {
    pool: PgPool,
    _scratch: Option<crate::db::scratch::ScratchDatabase>,
    fleet: Fleet,
    scope: Scope,
    fence: Fence,
    host: Uuid,
    daemon: Uuid,
    client: Uuid,
}
async fn fixture() -> Fixture {
    let (pool, scratch) = isolated_pool().await;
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
            "memory.manage_clients".into(),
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

    let fleet = Fleet::new(ItemStore::new(
        pool.clone(),
        AuthoritySelection::OwnedFixture,
    ));
    let host = Uuid::new_v4();
    let daemon = Uuid::new_v4();
    let client = fleet
        .enroll(
            &scope,
            &fence,
            AttestedHome {
                host,
                daemon,
                home: Home {
                    path: "/synthetic/owner".into(),
                    account: "fixture".into(),
                    uid: 1234,
                },
                authority_origin: "https://memory.example.invalid".into(),
            },
        )
        .await
        .unwrap();
    fleet
        .connection(&scope, &fence, host, daemon, true)
        .await
        .unwrap();
    Fixture {
        _scratch: Some(scratch),
        pool,
        fleet,
        scope,
        fence,
        host,
        daemon,
        client,
    }
}
async fn isolated_pool() -> (PgPool, crate::db::scratch::ScratchDatabase) {
    crate::db::scratch::ScratchDatabase::migrated("clients").await
}

impl Fixture {
    async fn request(&self, action: Action, key: &str) -> Result<Uuid> {
        let revision = self
            .fleet
            .status(&self.scope, &self.fence, self.host)
            .await?["revision"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        self.fleet
            .request(&self.scope, &self.fence, self.host, action, revision, key)
            .await
    }
    async fn delivery(&self, id: Uuid) -> Result<Command> {
        self.fleet
            .delivery(&self.scope, &self.fence, id, self.daemon)
            .await
    }
}
#[tokio::test]
async fn rotation_and_offline_revocation_fence_old_grants_and_delivery() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let id = f.request(Action::Install, "install").await.unwrap();
    let cmd = f.delivery(id).await.unwrap();
    let credential = cmd.credential.unwrap();
    let row: (Vec<String>, String) =
        sqlx::query_as("SELECT capabilities,token_hash FROM memory_facade_grants WHERE id=$1")
            .bind(credential.id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(!row.0.iter().any(|c| c.starts_with("memory.manage_")));
    assert_eq!(row.1, crate::auth::hash_secret(&credential.token));
    assert_eq!(f.request(Action::Install, "install").await.unwrap(), id);
    assert!(matches!(
        f.request(Action::Rotate, "install").await,
        Err(Error::Conflict)
    ));
    let rotate = f.request(Action::Rotate, "rotate").await.unwrap();
    let new = f.delivery(rotate).await.unwrap().credential.unwrap();
    assert_ne!(new.id, credential.id);
    let revoked: bool =
        sqlx::query_scalar("SELECT revoked_at IS NOT NULL FROM memory_facade_grants WHERE id=$1")
            .bind(credential.id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(revoked);
    assert!(matches!(f.delivery(id).await, Err(Error::NotFound)));
    f.fleet
        .connection(&f.scope, &f.fence, f.host, f.daemon, false)
        .await
        .unwrap();
    assert!(matches!(
        f.request(Action::Repair, "offline").await,
        Err(Error::Unavailable)
    ));
    let revoke = f.request(Action::Revoke, "revoke").await.unwrap();
    assert!(f.delivery(revoke).await.unwrap().credential.is_none());
    let report = f.fleet.status(&f.scope, &f.fence, f.host).await.unwrap();
    assert_eq!(report["server_revoked"], true);
    assert_eq!(report["cleanup_complete"], false);
    assert_eq!(report["host_state"], "offline");
    let durable: Value =
        sqlx::query_scalar("SELECT jsonb_agg(to_jsonb(q)) FROM memory_client_commands q")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(!durable.to_string().contains(&new.token));
}
#[tokio::test]
async fn wrong_scope_daemon_home_and_stale_report_are_denied() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let mut wrong = f.scope.clone();
    wrong.binding_id = Uuid::new_v4();
    assert!(matches!(
        f.fleet.status(&wrong, &f.fence, f.host).await,
        Err(Error::NotFound)
    ));
    let id = f.request(Action::Install, "install").await.unwrap();
    assert!(matches!(
        f.fleet
            .delivery(&f.scope, &f.fence, id, Uuid::new_v4())
            .await,
        Err(Error::NotFound)
    ));
    let command = f.delivery(id).await.unwrap();
    let report = Report {
        version: VERSION,
        client_id: f.client,
        binding_id: f.scope.binding_id,
        generation: command.generation,
        client_home: command.home.path.clone(),
        client_account: command.home.account.clone(),
        checked_at: OffsetDateTime::now_utc().unix_timestamp(),
        overall_state: State::Healthy,
        bundle_revision: Some(reports::bundle_revision().into()),
        policy: Some(f.fence.clone()),
        credential_id: command.credential.map(|c| c.id),
        components: Default::default(),
        cleanup_complete: false,
        workspaces: vec![],
        degraded_profiles: vec![],
    };
    let mut wrong = report.clone();
    wrong.client_home = "/synthetic/service".into();
    assert!(matches!(
        f.fleet
            .acknowledge(&f.scope, &f.fence, f.daemon, id, wrong)
            .await,
        Err(Error::Denied)
    ));
    let mut wrong = report.clone();
    wrong.checked_at -= 301;
    assert!(matches!(
        f.fleet
            .acknowledge(&f.scope, &f.fence, f.daemon, id, wrong)
            .await,
        Err(Error::Denied)
    ));
    f.fleet
        .acknowledge(&f.scope, &f.fence, f.daemon, id, report)
        .await
        .unwrap();
    let status = f.fleet.status(&f.scope, &f.fence, f.host).await.unwrap();
    assert_eq!(status["target_home"], "/synthetic/owner");
    assert_eq!(status["status"]["client_home"], "/synthetic/owner");
    assert_eq!(status["inventory_complete"], false);
}
#[tokio::test]
async fn policy_change_and_grant_revocation_fence_pending_setup() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let id = f.request(Action::Install, "install").await.unwrap();
    sqlx::query("UPDATE memory_item_store_state SET mode='off',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    assert!(matches!(f.delivery(id).await, Err(Error::Conflict)));
    sqlx::query(
        "UPDATE memory_facade_grants SET revoked_at=now() WHERE binding_id=$1 AND actor_id=$2",
    )
    .bind(f.scope.binding_id)
    .bind(f.scope.actor_id)
    .execute(&f.pool)
    .await
    .unwrap();
    assert!(matches!(f.delivery(id).await, Err(Error::NotFound)));
}

#[tokio::test]
async fn setup_canary_uses_real_promotion_and_retrieval_then_rolls_back() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let mut f = fixture().await;
    let result = f
        .fleet
        .canary(&f.scope, &f.fence, Uuid::new_v4())
        .await
        .unwrap();
    assert_eq!(result, "remember_accept_recall_cleanup_verified");
    let counts:(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM memory_write_candidates),(SELECT count(*) FROM memory_item_versions),(SELECT count(*) FROM memory_write_reviews)")
        .fetch_one(&f.pool).await.unwrap();
    assert_eq!(counts, (0, 0, 0));
    f.fence.mode = Mode::ReadOnly;
    f.fence.policy_epochs = vec![2, 1, 1];
    sqlx::query("UPDATE memory_item_store_state SET mode='read_only',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    assert_eq!(
        f.fleet
            .canary(&f.scope, &f.fence, Uuid::new_v4())
            .await
            .unwrap(),
        "recall_verified_write_skipped_by_policy"
    );
    f.fence.mode = Mode::Off;
    f.fence.policy_epochs = vec![3, 1, 1];
    sqlx::query("UPDATE memory_item_store_state SET mode='off',policy_epochs=ARRAY[3,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    assert_eq!(
        f.fleet
            .canary(&f.scope, &f.fence, Uuid::new_v4())
            .await
            .unwrap(),
        "configured_off"
    );
}

#[tokio::test]
async fn scoped_export_keeps_grant_history_but_never_private_material() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    use crate::memory::jobs::family::Family;
    let f = fixture().await;
    let id = f.request(Action::Install, "install").await.unwrap();
    let token = f.delivery(id).await.unwrap().credential.unwrap().token;
    f.request(Action::Rotate, "rotate").await.unwrap();
    let export = f.fleet.export_page(&f.scope, &f.fence, None).await.unwrap();
    assert_eq!(export["items"][0]["grants"].as_array().unwrap().len(), 2);
    for private in [
        token.as_str(),
        "/synthetic/owner",
        "token_hash",
        "credential_id",
    ] {
        assert!(!export.to_string().contains(private));
    }
    let preview = f
        .fleet
        .preview_erasure(&f.scope, &f.fence, f.client)
        .await
        .unwrap();
    let job = Uuid::new_v4();
    f.fleet
        .fence_erasure(
            &f.scope,
            &f.fence,
            f.client,
            crate::memory::store::items::Confirmation {
                preview_id: preview.id,
                digest: preview.digest,
            },
            job,
            1,
        )
        .await
        .unwrap();
    let mut fence = f.fence.clone();
    fence.deletion_watermark = 1;
    assert!(!f.fleet.erase_batch(&f.scope, &fence, job).await.unwrap());
    assert!(!f.fleet.verify_absent(&f.scope, &fence, job).await.unwrap());
    let request: Uuid = sqlx::query_scalar(
        "SELECT id FROM memory_client_commands WHERE client_id=$1 AND state='pending'",
    )
    .bind(f.client)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    let command = f
        .fleet
        .delivery(&f.scope, &fence, request, f.daemon)
        .await
        .unwrap();
    assert!(command.credential.is_none());
    let report = Report {
        version: VERSION,
        client_id: f.client,
        binding_id: f.scope.binding_id,
        generation: command.generation,
        client_home: command.home.path,
        client_account: command.home.account,
        checked_at: OffsetDateTime::now_utc().unix_timestamp(),
        overall_state: State::Revoked,
        bundle_revision: None,
        policy: None,
        credential_id: None,
        components: Default::default(),
        cleanup_complete: true,
        workspaces: vec![],
        degraded_profiles: vec![],
    };
    f.fleet
        .acknowledge(&f.scope, &fence, f.daemon, request, report.clone())
        .await
        .unwrap();
    assert!(f.fleet.erase_batch(&f.scope, &fence, job).await.unwrap());
    // Duplicate delivery after erasure cannot resurrect a scrubbed report/home.
    f.fleet
        .acknowledge(&f.scope, &fence, f.daemon, request, report)
        .await
        .unwrap();
    assert!(f.fleet.verify_absent(&f.scope, &fence, job).await.unwrap());
}

#[tokio::test]
async fn verification_receipts_resume_and_invalidate_after_client_or_credential_change() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let id = f.request(Action::Install, "install").await.unwrap();
    let cmd = f.delivery(id).await.unwrap();
    let credential = cmd.credential.unwrap().id;
    let report = Report {
        version: VERSION,
        client_id: f.client,
        binding_id: f.scope.binding_id,
        generation: cmd.generation,
        client_home: cmd.home.path,
        client_account: cmd.home.account,
        checked_at: OffsetDateTime::now_utc().unix_timestamp(),
        overall_state: State::Healthy,
        bundle_revision: Some(reports::bundle_revision().into()),
        policy: Some(f.fence.clone()),
        credential_id: Some(credential),
        components: std::collections::BTreeMap::from([(
            "credential".into(),
            Component {
                state: State::Healthy,
                installed: true,
                current: true,
                working: Some(true),
                expires_at: None,
            },
        )]),
        cleanup_complete: false,
        workspaces: vec![],
        degraded_profiles: vec![],
    };
    f.fleet
        .acknowledge(&f.scope, &f.fence, f.daemon, id, report)
        .await
        .unwrap();
    let status = f.fleet.status(&f.scope, &f.fence, f.host).await.unwrap();
    assert_eq!(status["coverage_state"], "verified");
    let revision: i64 = status["revision"].as_str().unwrap().parse().unwrap();
    let result = f
        .fleet
        .verify(&f.scope, &f.fence, f.host, revision, "probe")
        .await
        .unwrap();
    assert_eq!(
        result,
        f.fleet
            .verify(&f.scope, &f.fence, f.host, revision, "probe")
            .await
            .unwrap()
    );
    let probe = result["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(
        f.fleet.receipt(&f.scope, &f.fence, probe).await.unwrap()["status"],
        "completed"
    );
    assert_eq!(
        f.fleet.receipt(&f.scope, &f.fence, id).await.unwrap()["command"]["status"],
        "completed"
    );
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=now() WHERE id=$1")
        .bind(credential)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(f
        .fleet
        .verify(&f.scope, &f.fence, f.host, revision, "another-probe")
        .await
        .is_err());
    assert!(f
        .fleet
        .verify(&f.scope, &f.fence, f.host, revision, "probe")
        .await
        .is_err());
    assert_eq!(
        f.fleet.status(&f.scope, &f.fence, f.host).await.unwrap()["coverage_state"],
        "failed"
    );
    f.request(Action::Repair, "repair").await.unwrap();
    assert_eq!(
        f.fleet.status(&f.scope, &f.fence, f.host).await.unwrap()["verification"]["status"],
        "invalidated"
    );
    assert_eq!(
        f.fleet.receipt(&f.scope, &f.fence, probe).await.unwrap()["status"],
        "failed"
    );
}

#[tokio::test]
async fn workspace_provenance_follows_rotated_agent_without_replacing_source_history() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    f.request(Action::Install, "install").await.unwrap();
    let observation = crate::memory::domain::Observation {
        id: Uuid::new_v4(),
        repository_id: f.scope.repository_id.unwrap(),
        workspace_id: Uuid::new_v4(),
        host_id: f.host,
        commit_oid: Some("a".repeat(40)),
        branch_ref: None,
        dirty: false,
        source_sequence: 0,
    };
    let source = f
        .fleet
        .bind_workspace(
            &f.scope,
            &f.fence,
            f.client,
            f.daemon,
            workspaces::AttestedWorkspace {
                root: "/synthetic/owner/repo".into(),
                file_id: "1:2".into(),
                provider_session_id: "native-session-fixture".into(),
                transcript_roots: vec!["/synthetic/owner/transcripts".into()],
                source: crate::memory::capture::AttestedSource {
                    session_id: Uuid::new_v4(),
                    observation: observation.clone(),
                    agent: "codex".into(),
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
    let before: Uuid =
        sqlx::query_scalar("SELECT actor_id FROM memory_capture_sources WHERE id=$1")
            .bind(source)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let id = f.request(Action::Rotate, "rotate").await.unwrap();
    let cmd = f.delivery(id).await.unwrap();
    assert_eq!(cmd.workspaces["/synthetic/owner/repo"].source_id, source);
    assert_eq!(
        cmd.workspaces["/synthetic/owner/repo"].observation_id,
        observation.id
    );
    let after: Uuid = sqlx::query_scalar("SELECT actor_id FROM memory_capture_sources WHERE id=$1")
        .bind(source)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_ne!(before, after);
    let actor: Uuid = sqlx::query_scalar("SELECT actor_id FROM memory_facade_grants WHERE id=$1")
        .bind(cmd.credential.unwrap().id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(actor, after);
}

/// EX-301: the host's own route. PostgreSQL's answers are raised here on
/// purpose; the sequence counts every run, also those that were rolled back.
#[tokio::test]
async fn a_workspace_session_is_bound_again_only_after_a_deadlock_and_only_once() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    f.request(Action::Install, "install").await.unwrap();
    sqlx::raw_sql("CREATE SEQUENCE sources_written;
        CREATE FUNCTION synthetic_deadlock() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
         CASE nextval('sources_written')
          WHEN 1,5,6 THEN RAISE EXCEPTION 'synthetic' USING ERRCODE='40P01';
          WHEN 3 THEN RAISE EXCEPTION 'synthetic' USING ERRCODE='57014';
          WHEN 4 THEN RAISE EXCEPTION 'synthetic' USING ERRCODE='55P03';
          ELSE RETURN NULL; END CASE; END $$;
        CREATE TRIGGER synthetic_deadlock AFTER INSERT ON memory_capture_sources FOR EACH ROW EXECUTE FUNCTION synthetic_deadlock();")
        .execute(&f.pool).await.unwrap();
    let workspace = || workspaces::AttestedWorkspace {
        root: "/synthetic/owner/repo".into(),
        file_id: "1:2".into(),
        provider_session_id: "native-session-fixture".into(),
        transcript_roots: vec!["/synthetic/owner/transcripts".into()],
        source: crate::memory::capture::AttestedSource {
            session_id: Uuid::new_v4(),
            observation: crate::memory::domain::Observation {
                id: Uuid::new_v4(),
                repository_id: f.scope.repository_id.unwrap(),
                workspace_id: Uuid::new_v4(),
                host_id: f.host,
                commit_oid: None,
                branch_ref: None,
                dirty: false,
                source_sequence: 0,
            },
            agent: "codex".into(),
            client_version: 1,
            run_id: None,
            incarnation: Uuid::new_v4(),
            lineage: Uuid::new_v4(),
            excluded: true,
            internal: false,
        },
    };
    let runs = async || -> i64 {
        sqlx::query_scalar("SELECT last_value FROM sources_written")
            .fetch_one(&f.pool)
            .await
            .unwrap()
    };
    let bind = || {
        f.fleet
            .bind_workspace(&f.scope, &f.fence, f.client, f.daemon, workspace())
    };
    let source = bind().await.unwrap();
    assert_eq!(runs().await, 2);
    let stored: Vec<(Uuid, bool)> =
        sqlx::query_as("SELECT id,excluded FROM memory_capture_sources")
            .fetch_all(&f.pool)
            .await
            .unwrap();
    assert_eq!(stored, [(source, true)]);
    // A cancelled statement, a lock timeout, and a second deadlock in a row.
    for expected in [3, 4, 6] {
        assert_eq!(bind().await, Err(Error::Unavailable));
        assert_eq!(runs().await, expected);
    }
}

mod admitted_transactions;

pub(in crate::memory) mod bootstrap;
