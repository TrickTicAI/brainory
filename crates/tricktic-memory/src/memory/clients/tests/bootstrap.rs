use super::*;
use crate::memory::{
    clients::bootstrap::PreparedClient,
    control_plane::cutover_roster::{
        self as roster, Disposition, Manifest, Principal, Role, Root, Roster,
    },
    runtime_authority::{ClosedPreparation, RuntimeAuthority},
    store::items::ServiceIdentity,
};
use std::{collections::BTreeSet, fs, os::unix::fs::PermissionsExt, path::PathBuf, sync::Arc};

pub(in crate::memory) struct Setup {
    pub pool: PgPool,
    _scratch: Option<crate::db::scratch::ScratchDatabase>,
    pub fleet: Fleet,
    pub scope: Scope,
    pub fence: Fence,
    pub service: ServiceIdentity,
    pub token: String,
    pub manifest: Manifest,
    pub host: Uuid,
    pub daemon: Uuid,
    pub client: Uuid,
    pub directory: PathBuf,
}
impl Drop for Setup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}
impl Setup {
    fn root(&self) -> Root {
        // SAFETY: geteuid takes no arguments and has no preconditions.
        Root::open(
            &self.directory,
            unsafe { libc::geteuid() },
            self.manifest.root_id,
        )
        .unwrap()
    }
    pub(in crate::memory) fn context(&self) -> RuntimeAuthority {
        RuntimeAuthority::closed_preparation(
            self.pool.clone(),
            ClosedPreparation {
                root: Arc::new(self.root()),
                identity: self.manifest.identity.clone(),
                head: self.manifest.head().unwrap(),
                api_component_id: self.manifest.components[0].id,
                service_component_id: self.manifest.components[2].id,
                implementation_sha256: "a".repeat(64),
                configuration_sha256: "b".repeat(64),
            },
        )
    }
    async fn prepared(&self) -> PreparedClient {
        self.fleet
            .prepare_host(&self.scope, &self.fence, self.service, self.host)
            .await
            .unwrap()
    }
    async fn revision(&self) -> i64 {
        sqlx::query_scalar("SELECT revision FROM memory_clients WHERE id=$1")
            .bind(self.client)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
    fn home(&self) -> AttestedHome {
        AttestedHome {
            host: self.host,
            daemon: self.daemon,
            home: Home {
                account: "fixture".into(),
                path: "/synthetic/owner".into(),
                uid: 1234,
            },
            authority_origin: self.manifest.identity.origin.clone(),
        }
    }
    async fn republish(&mut self, desired: Disposition) {
        self.manifest.previous = Some(self.manifest.head().unwrap());
        self.manifest.revision += 1;
        self.manifest.publication_id = Uuid::new_v4();
        self.manifest.components[3].desired = desired;
        Roster::new(self.pool.clone(), self.root())
            .publish(&self.manifest)
            .await
            .unwrap();
        self.fleet = Fleet::new(self.context().store());
    }
}

pub(in crate::memory) async fn setup(enrolled: bool) -> Setup {
    let mut f = fixture().await;
    f.scope.capabilities.push("memory.integrate_clients".into());
    f.scope.grant_revision += 1;
    let grant:Uuid=sqlx::query_scalar("UPDATE memory_facade_grants SET capabilities=$2,revision=revision+1 WHERE actor_id=$1 RETURNING id")
        .bind(f.scope.actor_id).bind(&f.scope.capabilities).fetch_one(&f.pool).await.unwrap();
    let service = ServiceIdentity {
        credential_id: Uuid::new_v4(),
        grant_id: grant,
    };
    sqlx::query("INSERT INTO memory_service_credentials(id,grant_id,token_hash,expires_at) VALUES($1,$2,$3,clock_timestamp()+interval '1 hour')")
        .bind(service.credential_id).bind(grant).bind(crate::auth::hash_secret("synthetic-closed-fleet"))
        .execute(&f.pool).await.unwrap();
    let origin = "https://memory.example.invalid".to_owned();
    sqlx::query("UPDATE memory_facade_authorities SET base_url=$2 WHERE id=$1")
        .bind(f.scope.authority_id)
        .bind(&origin)
        .execute(&f.pool)
        .await
        .unwrap();
    f.fence.mode = Mode::Off;
    f.fence.paused = true;
    f.fence.policy_epochs[0] += 1;
    sqlx::query("UPDATE memory_item_store_state SET fixture_only=false,mode='off',paused=true,restore_ready=false,policy_epochs=$2 WHERE binding_id=$1")
        .bind(f.scope.binding_id).bind(&f.fence.policy_epochs).execute(&f.pool).await.unwrap();
    let role: String = sqlx::query_scalar("SELECT current_user::text")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    let component = |role, principal| roster::Component {
        id: Uuid::new_v4(),
        role,
        principal,
        desired: Disposition::Active,
        implementation_sha256: "a".repeat(64),
        configuration_sha256: "b".repeat(64),
        native_paths: BTreeSet::new(),
    };
    let (client, host, daemon) = if enrolled {
        (f.client, f.host, f.daemon)
    } else {
        (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4())
    };
    let mut native = component(
        Role::NativeHome,
        Principal::Client {
            id: client,
            host_id: host,
            daemon_id: daemon,
            account: "fixture".into(),
            home: "/synthetic/owner".into(),
        },
    );
    native.native_paths = BTreeSet::from(["cli".into(), "mcp".into()]);
    let manifest = Manifest {
        contract: roster::VERSION.into(),
        root_id: Uuid::new_v4(),
        revision: 1,
        publication_id: Uuid::new_v4(),
        previous: None,
        identity: roster::Identity {
            installation_id: f.scope.installation_id,
            authority_id: f.scope.authority_id,
            authority_epoch: f.scope.authority_epoch,
            tenant_id: f.scope.tenant_id,
            binding_id: f.scope.binding_id,
            binding_revision: f.scope.binding_revision,
            origin,
        },
        components: vec![
            component(Role::Api, Principal::DatabaseRole { name: role.clone() }),
            component(Role::Worker, Principal::DatabaseRole { name: role }),
            component(
                Role::Ade,
                Principal::ServiceCredential {
                    id: service.credential_id,
                },
            ),
            native,
        ],
    };
    let directory = std::env::temp_dir().join(format!("memory-bootstrap-{}", Uuid::new_v4()));
    fs::create_dir(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    let mut result = Setup {
        pool: f.pool,
        _scratch: f._scratch,
        fleet: f.fleet,
        scope: f.scope,
        fence: f.fence,
        service,
        token: "synthetic-closed-fleet".into(),
        manifest,
        host,
        daemon,
        client,
        directory,
    };
    Roster::new(result.pool.clone(), result.root())
        .publish(&result.manifest)
        .await
        .unwrap();
    result.fleet = Fleet::new(result.context().store());
    result
}

fn report(command: &Command, state: State) -> Report {
    Report {
        version: VERSION,
        client_id: command.client_id,
        binding_id: command.binding_id,
        generation: command.generation,
        client_home: command.home.path.clone(),
        client_account: command.home.account.clone(),
        checked_at: OffsetDateTime::now_utc().unix_timestamp(),
        overall_state: state.clone(),
        bundle_revision: Some(reports::bundle_revision().into()),
        policy: Some(command.fence.clone()),
        credential_id: command.credential.as_ref().map(|c| c.id),
        components: Default::default(),
        cleanup_complete: state == State::Revoked,
        workspaces: vec![],
        degraded_profiles: vec![],
    }
}

#[tokio::test]
async fn pinned_initial_home_install_delivery_and_ack_stay_closed() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = setup(false).await;
    assert_eq!(f.prepared().await.enroll(f.home()).await.unwrap(), f.client);
    assert_eq!(f.prepared().await.enroll(f.home()).await.unwrap(), f.client);
    assert!(matches!(
        f.prepared().await.connection(Uuid::new_v4(), true).await,
        Err(Error::Denied)
    ));
    f.prepared().await.connection(f.daemon, true).await.unwrap();
    let revision = f.revision().await;
    let id = f
        .prepared()
        .await
        .request(Action::Install, revision, "closed-install")
        .await
        .unwrap();
    assert_eq!(
        f.prepared()
            .await
            .request(Action::Install, revision, "closed-install")
            .await
            .unwrap(),
        id
    );
    assert_eq!(
        f.prepared().await.pending_delivery(id).await.unwrap(),
        Some(f.daemon)
    );
    assert!(matches!(
        f.prepared().await.delivery(id, Uuid::new_v4()).await,
        Err(Error::Denied)
    ));
    let command = f.prepared().await.delivery(id, f.daemon).await.unwrap();
    assert_eq!(command.client_id, f.client);
    assert!(command.credential.is_some());
    f.prepared()
        .await
        .delivery_failed(
            id,
            f.daemon,
            memory_protocol::memory::integration::DeliveryFailure::Timeout,
        )
        .await
        .unwrap();
    assert_eq!(
        f.prepared().await.pending_delivery(id).await.unwrap(),
        Some(f.daemon)
    );
    let mut wrong = report(&command, State::Healthy);
    wrong.client_home = "/wrong/home".into();
    assert!(matches!(
        f.prepared().await.acknowledge(id, f.daemon, wrong).await,
        Err(Error::Denied)
    ));
    let ack = report(&command, State::Healthy);
    f.prepared()
        .await
        .acknowledge(id, f.daemon, ack.clone())
        .await
        .unwrap();
    f.prepared()
        .await
        .acknowledge(id, f.daemon, ack)
        .await
        .unwrap();
    assert_eq!(
        f.prepared().await.receipt(id).await.unwrap()["command"]["status"],
        "completed"
    );
    let state:(bool,String,bool,bool)=sqlx::query_as("SELECT fixture_only,mode,paused,restore_ready FROM memory_item_store_state WHERE binding_id=$1").bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
    assert_eq!(state, (false, "off".into(), true, false));
    assert!(matches!(
        f.fleet
            .store
            .access(&f.scope, &f.fence, "remember", true)
            .await,
        Err(Error::Unavailable)
    ));
    assert_eq!(
        f.prepared().await.status().await.unwrap()["inventory_complete"],
        false
    );
}

#[tokio::test]
async fn offline_roster_revokes_all_history_preserves_cleanup_and_denies_setup_reentry() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let mut f = setup(true).await;
    let install = f
        .prepared()
        .await
        .request(
            Action::Install,
            f.revision().await,
            "install-before-offline",
        )
        .await
        .unwrap();
    let current = f
        .prepared()
        .await
        .delivery(install, f.daemon)
        .await
        .unwrap()
        .credential
        .unwrap()
        .id;
    // A independently restored historical key must also be revoked, not only the
    // current credential. This is disposable synthetic history, never live data.
    let historical = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,token_hash,credential_id,capabilities,sensitivities,expires_at) VALUES($1,$2,$3,'agent',$4,$1,ARRAY['recall'],ARRAY['internal'],clock_timestamp()+interval '1 hour')")
        .bind(historical).bind(f.scope.binding_id).bind(Uuid::new_v4()).bind(format!("synthetic-{historical}")).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_client_credentials(client_id,grant_id) VALUES($1,$2)")
        .bind(f.client)
        .bind(historical)
        .execute(&f.pool)
        .await
        .unwrap();
    f.republish(Disposition::FencedOffline).await;
    let revision = f.revision().await;
    for action in [
        Action::Install,
        Action::Repair,
        Action::Refresh,
        Action::Rotate,
    ] {
        assert!(matches!(
            f.prepared()
                .await
                .request(action, revision, "denied-setup")
                .await,
            Err(Error::Denied)
        ));
    }
    assert!(matches!(
        f.prepared().await.enroll(f.home()).await,
        Err(Error::Denied)
    ));
    assert!(matches!(
        f.prepared().await.connection(f.daemon, true).await,
        Err(Error::Denied)
    ));
    assert!(matches!(
        f.prepared().await.delivery(install, f.daemon).await,
        Err(Error::Denied)
    ));
    let revoke = f
        .prepared()
        .await
        .request(Action::Revoke, revision, "offline-revoke")
        .await
        .unwrap();
    assert_eq!(
        f.prepared()
            .await
            .request(Action::Revoke, revision, "offline-revoke")
            .await
            .unwrap(),
        revoke
    );
    let revoked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_facade_grants WHERE id=ANY($1) AND revoked_at IS NOT NULL",
    )
    .bind(vec![current, historical])
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(revoked, 2);
    let pending_setup:i64=sqlx::query_scalar("SELECT count(*) FROM memory_client_commands WHERE client_id=$1 AND state='pending' AND action!='revoke'").bind(f.client).fetch_one(&f.pool).await.unwrap();
    assert_eq!(pending_setup, 0);
    f.prepared()
        .await
        .delivery_failed(
            revoke,
            f.daemon,
            memory_protocol::memory::integration::DeliveryFailure::TransportLost,
        )
        .await
        .unwrap();
    assert_eq!(
        f.prepared().await.pending_delivery(revoke).await.unwrap(),
        Some(f.daemon)
    );
    let cleanup = f.prepared().await.delivery(revoke, f.daemon).await.unwrap();
    assert!(cleanup.credential.is_none());
    f.prepared()
        .await
        .acknowledge(revoke, f.daemon, report(&cleanup, State::Revoked))
        .await
        .unwrap();
    let status = f.prepared().await.status().await.unwrap();
    assert_eq!(status["cleanup_complete"], true);
    assert_eq!(status["allowed_actions"], json!(["revoke"]));
}

async fn durable(pool: &PgPool) -> Vec<Value> {
    let mut values = Vec::new();
    for table in [
        "memory_clients",
        "memory_client_commands",
        "memory_client_credentials",
        "memory_facade_grants",
        "memory_capture_sources",
        "memory_item_store_state",
    ] {
        let query=format!("SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text),'[]'::jsonb) FROM {table} r");
        values.push(sqlx::query_scalar(&query).fetch_one(pool).await.unwrap());
    }
    values
}

#[tokio::test]
async fn wrong_pinned_identity_and_conflicting_attestation_leave_no_changes() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let mut f = setup(true).await;
    let before = durable(&f.pool).await;
    let mut wrong = f.home();
    wrong.home.uid += 1;
    assert!(matches!(
        f.prepared().await.enroll(wrong).await,
        Err(Error::Conflict)
    ));
    assert_eq!(durable(&f.pool).await, before);
    // Same attested host/home under a newly proposed roster ID cannot silently
    // acquire the historical enrollment's identity.
    if let Principal::Client { id, .. } = &mut f.manifest.components[3].principal {
        *id = Uuid::new_v4();
    }
    // Build predecessor from the last published manifest, before editing IDs.
    f.manifest.previous = Some(
        f.fleet
            .store
            .context()
            .preparation(f.scope.binding_id)
            .unwrap()
            .head
            .clone(),
    );
    f.manifest.revision += 1;
    f.manifest.publication_id = Uuid::new_v4();
    Roster::new(f.pool.clone(), f.root())
        .publish(&f.manifest)
        .await
        .unwrap();
    f.fleet = Fleet::new(f.context().store());
    assert!(matches!(
        f.prepared().await.enroll(f.home()).await,
        Err(Error::Conflict)
    ));
    assert_eq!(durable(&f.pool).await, before);
}

#[tokio::test]
async fn retired_cleanup_retry_cannot_revoke_a_new_generation() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = setup(true).await;
    f.prepared()
        .await
        .request(Action::Revoke, f.revision().await, "old-cleanup")
        .await
        .unwrap();
    let id = f
        .prepared()
        .await
        .request(Action::Install, f.revision().await, "fresh-install")
        .await
        .unwrap();
    assert!(f
        .prepared()
        .await
        .delivery(id, f.daemon)
        .await
        .unwrap()
        .credential
        .is_some());
    let before = durable(&f.pool).await;
    assert!(matches!(
        f.prepared()
            .await
            .request(Action::Revoke, 1, "old-cleanup")
            .await,
        Err(Error::Conflict)
    ));
    assert_eq!(durable(&f.pool).await, before);
}

#[tokio::test]
async fn wrong_historical_grant_class_is_denied_before_revocation() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = setup(true).await;
    let id = f
        .prepared()
        .await
        .request(Action::Install, f.revision().await, "seed-key")
        .await
        .unwrap();
    assert!(f
        .prepared()
        .await
        .delivery(id, f.daemon)
        .await
        .unwrap()
        .credential
        .is_some());
    sqlx::query("INSERT INTO memory_client_credentials(client_id,grant_id) VALUES($1,$2)")
        .bind(f.client)
        .bind(f.service.grant_id)
        .execute(&f.pool)
        .await
        .unwrap();
    let before = durable(&f.pool).await;
    assert!(matches!(
        f.prepared()
            .await
            .request(Action::Revoke, f.revision().await, "bad-history")
            .await,
        Err(Error::Denied)
    ));
    assert_eq!(durable(&f.pool).await, before);
}

#[tokio::test]
async fn failed_final_authority_check_rolls_back_issued_key_command_and_generation() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = setup(true).await;
    let revision = f.revision().await;
    let before = durable(&f.pool).await;
    let mut p = f
        .fleet
        .store
        .prepare_fleet(&f.scope, &f.fence, f.service, f.manifest.components[3].id)
        .await
        .unwrap();
    let command = admitted::request(
        &mut p.access,
        f.host,
        Action::Install,
        revision,
        "rollback-key",
    )
    .await
    .unwrap();
    let issued:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_client_commands q JOIN memory_clients c ON c.id=q.client_id WHERE q.id=$1 AND c.credential_id IS NOT NULL)")
        .bind(command).fetch_one(&mut *p.access.tx).await.unwrap();
    assert!(issued);
    sqlx::query("UPDATE memory_facade_grants SET expires_at=clock_timestamp()-interval '1 second' WHERE id=$1")
        .bind(f.service.grant_id).execute(&mut *p.access.tx).await.unwrap();
    assert!(matches!(p.access.commit().await, Err(Error::Denied)));
    assert_eq!(durable(&f.pool).await, before);
}

mod workspaces;
