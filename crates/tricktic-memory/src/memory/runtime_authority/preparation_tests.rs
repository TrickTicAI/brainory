use super::*;
use crate::memory::control_plane::cutover_roster::*;
use crate::memory::store::items::{Error, ServiceIdentity};
use memory_protocol::memory::{ActorKind, Fence, Mode, Scope};
use sqlx::PgPool;
use std::{collections::BTreeSet, fs, os::unix::fs::PermissionsExt, path::PathBuf};

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("memory-roster-test-{}", Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        Self(path)
    }
    fn root(&self, id: Uuid) -> Root {
        // SAFETY: geteuid has no preconditions.
        Root::open(&self.0, unsafe { libc::geteuid() }, id).unwrap()
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn manifest() -> Manifest {
    let component = |role, principal| Component {
        id: Uuid::new_v4(),
        role,
        principal,
        desired: Disposition::Active,
        implementation_sha256: "a".repeat(64),
        configuration_sha256: "b".repeat(64),
        native_paths: BTreeSet::new(),
    };
    Manifest {
        contract: VERSION.into(),
        root_id: Uuid::new_v4(),
        revision: 1,
        publication_id: Uuid::new_v4(),
        previous: None,
        identity: Identity {
            installation_id: Uuid::new_v4(),
            authority_id: Uuid::new_v4(),
            authority_epoch: 1,
            tenant_id: Uuid::new_v4(),
            binding_id: Uuid::new_v4(),
            binding_revision: 1,
            origin: "https://memory.invalid/".into(),
        },
        components: vec![
            component(
                Role::Api,
                Principal::DatabaseRole {
                    name: "memory_runtime".into(),
                },
            ),
            component(
                Role::Worker,
                Principal::DatabaseRole {
                    name: "memory_runtime".into(),
                },
            ),
            component(
                Role::Ade,
                Principal::ServiceCredential { id: Uuid::new_v4() },
            ),
            Component {
                id: Uuid::new_v4(),
                role: Role::NativeHome,
                principal: Principal::Client {
                    id: Uuid::new_v4(),
                    host_id: Uuid::new_v4(),
                    daemon_id: Uuid::new_v4(),
                    account: "synthetic".into(),
                    home: "/synthetic/home".into(),
                },
                desired: Disposition::FencedOffline,
                implementation_sha256: "c".repeat(64),
                configuration_sha256: "d".repeat(64),
                native_paths: BTreeSet::from(["cli".into(), "mcp".into()]),
            },
        ],
    }
}
async fn target(m: &Manifest) -> sqlx::PgPool {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let i = &m.identity;
    let user = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,display_name) VALUES($1,'synthetic inactive roster owner')")
        .bind(user)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO memory_facade_authorities(id,installation_id,base_url,epoch) VALUES($1,$2,$3,$4)")
        .bind(i.authority_id).bind(i.installation_id).bind(&i.origin).bind(i.authority_epoch).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES($1,$2,$3,'synthetic')")
        .bind(i.tenant_id).bind(user).bind(i.authority_id).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,'project','synthetic')")
        .bind(i.binding_id).bind(i.tenant_id).bind(Uuid::new_v4()).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,mode,paused,restore_ready) VALUES($1,false,ARRAY[1,1,1],1,'off',true,false)")
        .bind(i.binding_id).execute(&pool).await.unwrap();
    pool
}

fn fence() -> Fence {
    Fence {
        policy_epochs: vec![1, 1, 1],
        permission_revision: 1,
        deletion_watermark: 0,
        mode: Mode::Off,
        paused: true,
    }
}

struct Fixture {
    pool: PgPool,
    manifest: Manifest,
    directory: Directory,
    scope: Scope,
    service: ServiceIdentity,
    unlisted_service: Uuid,
}
impl Fixture {
    async fn new() -> Self {
        let manifest = manifest();
        let pool = target(&manifest).await;
        Self::for_binding(manifest, pool).await
    }
    async fn for_binding(mut manifest: Manifest, pool: PgPool) -> Self {
        let directory = Directory::new();
        let user: String = sqlx::query_scalar("SELECT current_user::text")
            .fetch_one(&pool)
            .await
            .unwrap();
        for c in &mut manifest.components[..2] {
            c.principal = Principal::DatabaseRole { name: user.clone() };
        }
        let owner = Uuid::new_v4();
        let actor = Uuid::new_v4();
        let capabilities = vec![
            "memory.manage_clients".to_owned(),
            "memory.integrate_clients".to_owned(),
        ];
        sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$1,$4,ARRAY['internal'],false,clock_timestamp()+interval '1 hour')")
            .bind(owner).bind(manifest.identity.binding_id).bind(actor).bind(&capabilities).execute(&pool).await.unwrap();
        let Principal::ServiceCredential { id } = manifest.components[2].principal else {
            panic!("service expected")
        };
        let unlisted_service = Uuid::new_v4();
        for sid in [id, unlisted_service] {
            sqlx::query("INSERT INTO memory_service_credentials(id,grant_id,token_hash,expires_at) VALUES($1,$2,$3,clock_timestamp()+interval '1 hour')").bind(sid).bind(owner).bind(format!("synthetic-{sid}")).execute(&pool).await.unwrap();
        }
        Roster::new(pool.clone(), directory.root(manifest.root_id))
            .publish(&manifest)
            .await
            .unwrap();
        let i = &manifest.identity;
        let repository =
            sqlx::query_scalar("SELECT repository_id FROM memory_facade_bindings WHERE id=$1")
                .bind(i.binding_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        let scope = Scope {
            tenant_id: i.tenant_id,
            actor_id: actor,
            installation_id: i.installation_id,
            authority_id: i.authority_id,
            authority_epoch: i.authority_epoch,
            binding_id: i.binding_id,
            binding_revision: i.binding_revision,
            repository_id: repository,
            scope_type: "project".into(),
            upstream_owner_id: "synthetic".into(),
            upstream_project_id: "synthetic".into(),
            actor_kind: ActorKind::Owner,
            grant_revision: 1,
            capabilities,
            sensitivities: vec!["internal".into()],
            read_only: false,
        };
        Self {
            pool,
            manifest,
            directory,
            scope,
            service: ServiceIdentity {
                credential_id: id,
                grant_id: owner,
            },
            unlisted_service,
        }
    }
    fn config(&self) -> ClosedPreparation {
        ClosedPreparation {
            root: Arc::new(self.directory.root(self.manifest.root_id)),
            identity: self.manifest.identity.clone(),
            head: self.manifest.head().unwrap(),
            api_component_id: self.manifest.components[0].id,
            service_component_id: self.manifest.components[2].id,
            implementation_sha256: "a".repeat(64),
            configuration_sha256: "b".repeat(64),
        }
    }
    fn context(&self) -> RuntimeAuthority {
        RuntimeAuthority::closed_preparation(self.pool.clone(), self.config())
    }
    fn home(&self) -> Uuid {
        self.manifest.components[3].id
    }
}

#[tokio::test]
async fn closed_preparation_admits_exact_metadata_without_enabling_ordinary_access() {
    let f = Fixture::new().await;
    let context = f.context();
    let store = context.store();
    assert!(!context.enabled());
    assert!(context.is_closed_preparation());
    assert!(context.same_context(&context.clone()));
    assert!(!context.same_context(&RuntimeAuthority::unavailable(f.pool.clone())));
    assert!(!context.same_context(&f.context()));
    let prepared = store
        .prepare_fleet(&f.scope, &fence(), f.service, f.home())
        .await
        .unwrap();
    assert_eq!(prepared.desired.id, f.home());
    assert_eq!(prepared.desired.desired, Disposition::FencedOffline);
    assert_eq!(prepared.origin, f.manifest.identity.origin);
    prepared.access.commit().await.unwrap();
    store
        .prepare_service_metadata(&f.scope, &fence(), f.service)
        .await
        .unwrap()
        .commit()
        .await
        .unwrap();
    assert!(matches!(
        store
            .access(&f.scope, &fence(), "memory.manage_clients", true)
            .await,
        Err(Error::Unavailable)
    ));
    let Principal::Client { id, host_id, .. } = f.manifest.components[3].principal else {
        panic!("client expected")
    };
    assert_eq!(
        context
            .home_component(f.scope.binding_id, Some(host_id), None)
            .unwrap(),
        f.home()
    );
    assert_eq!(
        context
            .home_component(f.scope.binding_id, None, Some(id))
            .unwrap(),
        f.home()
    );
    assert!(context
        .home_component(f.scope.binding_id, Some(host_id), Some(id))
        .is_err());
}

#[tokio::test]
async fn closed_preparation_rejects_service_alias_scope_forgery_role_and_configuration_mismatch() {
    let f = Fixture::new().await;
    let store = f.context().store();
    let unlisted = ServiceIdentity {
        credential_id: f.unlisted_service,
        grant_id: f.service.grant_id,
    };
    assert!(matches!(
        store
            .prepare_fleet(&f.scope, &fence(), unlisted, f.home())
            .await,
        Err(Error::Denied)
    ));
    let mut scope = f.scope.clone();
    scope.capabilities.push("remember".into());
    assert!(matches!(
        store
            .prepare_fleet(&scope, &fence(), f.service, f.home())
            .await,
        Err(Error::Conflict)
    ));
    let mut stale = fence();
    stale.policy_epochs[0] += 1;
    assert!(matches!(
        store
            .prepare_fleet(&f.scope, &stale, f.service, f.home())
            .await,
        Err(Error::Conflict)
    ));
    let mut config = f.config();
    config.api_component_id = f.manifest.components[1].id;
    assert!(matches!(
        RuntimeAuthority::closed_preparation(f.pool.clone(), config)
            .store()
            .prepare_fleet(&f.scope, &fence(), f.service, f.home())
            .await,
        Err(Error::Denied)
    ));
    let mut config = f.config();
    config.configuration_sha256 = "e".repeat(64);
    assert!(matches!(
        RuntimeAuthority::closed_preparation(f.pool.clone(), config)
            .store()
            .prepare_fleet(&f.scope, &fence(), f.service, f.home())
            .await,
        Err(Error::Denied)
    ));
    sqlx::query("UPDATE memory_service_credentials SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(f.service.credential_id)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(matches!(
        store
            .prepare_fleet(&f.scope, &fence(), f.service, f.home())
            .await,
        Err(Error::Denied)
    ));
}

#[tokio::test]
async fn closed_preparation_requires_actual_off_paused_restore_closed_state() {
    for (mode, paused, restore) in [
        ("read_only", true, false),
        ("off", false, false),
        ("off", true, true),
    ] {
        let f = Fixture::new().await;
        let store = f.context().store();
        sqlx::query("UPDATE memory_item_store_state SET mode=$2,paused=$3,restore_ready=$4,policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1").bind(f.scope.binding_id).bind(mode).bind(paused).bind(restore).execute(&f.pool).await.unwrap();
        let mut current = fence();
        current.mode = if mode == "off" {
            Mode::Off
        } else {
            Mode::ReadOnly
        };
        current.paused = paused;
        current.policy_epochs = vec![2, 1, 1];
        assert!(matches!(
            store
                .prepare_fleet(&f.scope, &current, f.service, f.home())
                .await,
            Err(Error::Denied)
        ));
    }
}

#[tokio::test]
async fn metadata_read_only_grant_cannot_be_used_for_fleet_writes() {
    let mut f = Fixture::new().await;
    let store = f.context().store();
    sqlx::query("UPDATE memory_facade_grants SET read_only=true WHERE id=$1")
        .bind(f.service.grant_id)
        .execute(&f.pool)
        .await
        .unwrap();
    f.scope.read_only = true;
    store
        .prepare_service_metadata(&f.scope, &fence(), f.service)
        .await
        .unwrap()
        .commit()
        .await
        .unwrap();
    assert!(matches!(
        store
            .prepare_fleet(&f.scope, &fence(), f.service, f.home())
            .await,
        Err(Error::Denied)
    ));
}

#[tokio::test]
async fn preparation_commit_rolls_back_restore_or_external_head_changes() {
    for open_restore in [true, false] {
        let f = Fixture::new().await;
        let store = f.context().store();
        let mut a = store
            .prepare_fleet(&f.scope, &fence(), f.service, f.home())
            .await
            .unwrap()
            .access;
        sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1").bind(f.scope.binding_id).execute(&mut *a.tx).await.unwrap();
        if open_restore {
            // Restore readiness is deliberately not represented by Fence.
            sqlx::query(
                "UPDATE memory_item_store_state SET restore_ready=true WHERE binding_id=$1",
            )
            .bind(f.scope.binding_id)
            .execute(&mut *a.tx)
            .await
            .unwrap();
        } else {
            let mut changed = f.manifest.clone();
            changed.previous = Some(f.manifest.head().unwrap());
            changed.revision += 1;
            changed.publication_id = Uuid::new_v4();
            fs::write(
                f.directory.0.join("head.json"),
                serde_json::to_vec(&changed.head().unwrap()).unwrap(),
            )
            .unwrap();
        }
        assert_eq!(
            a.commit().await,
            Err(if open_restore {
                Error::Denied
            } else {
                Error::Conflict
            })
        );
        let row:(i64,bool)=sqlx::query_as("SELECT snapshot_revision,restore_ready FROM memory_item_store_state WHERE binding_id=$1").bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
        assert_eq!(row, (1, false));
    }
}

impl Fixture {
    async fn agent(&mut self) -> (Scope, Uuid, Uuid) {
        let mut next = self.manifest.clone();
        next.previous = Some(self.manifest.head().unwrap());
        next.revision += 1;
        next.publication_id = Uuid::new_v4();
        next.components[3].desired = Disposition::Active;
        Roster::new(self.pool.clone(), self.directory.root(next.root_id))
            .publish(&next)
            .await
            .unwrap();
        self.manifest = next;
        let grant = Uuid::new_v4();
        let credential = Uuid::new_v4();
        let actor = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,token_hash,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'agent',$4,$5,ARRAY['recall','remember'],ARRAY['internal'],false,clock_timestamp()+interval '1 hour')")
            .bind(grant).bind(self.scope.binding_id).bind(actor).bind(format!("synthetic-{grant}")).bind(credential).execute(&self.pool).await.unwrap();
        let Principal::Client {
            id,
            host_id,
            daemon_id,
            account,
            home,
        } = &self.manifest.components[3].principal
        else {
            panic!("client expected")
        };
        sqlx::query("INSERT INTO memory_clients(id,binding_id,host_id,daemon_id,owner_actor,home,origin,credential_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
            .bind(id).bind(self.scope.binding_id).bind(host_id).bind(daemon_id).bind(self.scope.actor_id).bind(serde_json::json!({"account":account,"path":home,"uid":1000})).bind(&self.manifest.identity.origin).bind(grant).execute(&self.pool).await.unwrap();
        sqlx::query("INSERT INTO memory_client_credentials(client_id,grant_id) VALUES($1,$2)")
            .bind(id)
            .bind(grant)
            .execute(&self.pool)
            .await
            .unwrap();
        let mut scope = self.scope.clone();
        scope.actor_id = actor;
        scope.actor_kind = ActorKind::Agent;
        scope.capabilities = vec!["recall".into(), "remember".into()];
        (scope, grant, credential)
    }
}

#[tokio::test]
async fn installed_agent_metadata_preserves_agent_identity_without_owner_or_memory_access() {
    let mut f = Fixture::new().await;
    let (scope, grant, credential) = f.agent().await;
    let store = f.context().store();
    let a = store
        .prepare_agent_metadata(&scope, &fence(), grant, credential)
        .await
        .unwrap();
    assert_eq!(a.scope.actor_kind, ActorKind::Agent);
    assert_eq!(a.scope.actor_id, scope.actor_id);
    a.commit().await.unwrap();
    // Grant ID and credential ID are distinct and must never be interchanged.
    assert!(matches!(
        store
            .prepare_agent_metadata(&scope, &fence(), grant, grant)
            .await,
        Err(Error::Denied)
    ));
    assert!(matches!(
        store
            .prepare_agent_metadata(
                &f.scope,
                &fence(),
                f.service.grant_id,
                f.service.credential_id
            )
            .await,
        Err(Error::Denied)
    ));
    assert!(matches!(
        store.access(&scope, &fence(), "recall", false).await,
        Err(Error::Unavailable)
    ));
}

#[tokio::test]
async fn agent_metadata_rejects_changed_home_and_expired_current_grant() {
    for change_home in [true, false] {
        let mut f = Fixture::new().await;
        let (scope, grant, credential) = f.agent().await;
        let store = f.context().store();
        if change_home {
            sqlx::query("UPDATE memory_clients SET home=jsonb_set(home,'{path}','\"/different-owner\"'::jsonb) WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
        } else {
            sqlx::query("UPDATE memory_facade_grants SET expires_at=clock_timestamp()-interval '1 second' WHERE id=$1").bind(grant).execute(&f.pool).await.unwrap();
        }
        assert!(store
            .prepare_agent_metadata(&scope, &fence(), grant, credential)
            .await
            .is_err());
    }
}

#[tokio::test]
async fn agent_metadata_rechecks_credential_identity_at_commit_and_requires_active_roster() {
    let mut f = Fixture::new().await;
    let (scope, grant, credential) = f.agent().await;
    let store = f.context().store();
    let mut a = store
        .prepare_agent_metadata(&scope, &fence(), grant, credential)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_facade_grants SET credential_id=$2 WHERE id=$1")
        .bind(grant)
        .bind(Uuid::new_v4())
        .execute(&mut *a.tx)
        .await
        .unwrap();
    assert_eq!(a.commit().await, Err(Error::Denied));
    let unchanged: Uuid =
        sqlx::query_scalar("SELECT credential_id FROM memory_facade_grants WHERE id=$1")
            .bind(grant)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(unchanged, credential);
    let mut next = f.manifest.clone();
    next.previous = Some(f.manifest.head().unwrap());
    next.revision += 1;
    next.publication_id = Uuid::new_v4();
    next.components[3].desired = Disposition::FencedOffline;
    Roster::new(f.pool.clone(), f.directory.root(next.root_id))
        .publish(&next)
        .await
        .unwrap();
    f.manifest = next;
    assert!(matches!(
        f.context()
            .store()
            .prepare_agent_metadata(&scope, &fence(), grant, credential)
            .await,
        Err(Error::Denied)
    ));
}

mod multi_binding;
