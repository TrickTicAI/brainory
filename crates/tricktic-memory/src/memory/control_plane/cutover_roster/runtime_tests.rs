use super::*;
use memory_protocol::memory::Mode;
use serde_json::json;
use sqlx::PgPool;
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};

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
async fn grant(pool: &PgPool, binding: Uuid, kind: &str) -> Uuid {
    let id = Uuid::new_v4();
    let hash = (kind == "agent").then(|| format!("synthetic-{id}"));
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,token_hash,credential_id,capabilities,sensitivities,expires_at) VALUES($1,$2,$3,$4,$5,$1,ARRAY['recall'],ARRAY['internal'],clock_timestamp()+interval '1 hour')")
        .bind(id).bind(binding).bind(Uuid::new_v4()).bind(kind).bind(hash).execute(pool).await.unwrap();
    id
}
async fn enrolled(pool: &PgPool, m: &Manifest, revoked: bool) -> (Uuid, Uuid, Uuid) {
    let c = &m.components[3];
    let Principal::Client {
        id,
        host_id,
        daemon_id,
        account,
        home,
    } = &c.principal
    else {
        panic!("client expected")
    };
    let old = grant(pool, m.identity.binding_id, "agent").await;
    let current = grant(pool, m.identity.binding_id, "agent").await;
    sqlx::query("INSERT INTO memory_clients(id,binding_id,host_id,daemon_id,owner_actor,home,origin,credential_id,revoked) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
        .bind(id).bind(m.identity.binding_id).bind(host_id).bind(daemon_id).bind(Uuid::new_v4()).bind(json!({"account":account,"path":home,"uid":1000})).bind(&m.identity.origin).bind(current).bind(revoked).execute(pool).await.unwrap();
    for g in [old, current] {
        sqlx::query("INSERT INTO memory_client_credentials(client_id,grant_id) VALUES($1,$2)")
            .bind(id)
            .bind(g)
            .execute(pool)
            .await
            .unwrap();
    }
    (*id, old, current)
}
async fn admission(root: &Root, pool: &PgPool, m: &Manifest) -> RuntimeAdmission<'static> {
    RuntimePin::acquire(root, &m.identity, &m.head().unwrap())
        .unwrap()
        .admit(pool.begin().await.unwrap(), &fence())
        .await
        .unwrap()
}

#[tokio::test]
async fn runtime_pin_survives_phase_change_and_retains_external_lock_through_commit() {
    let m = manifest();
    let pool = target(&m).await;
    let d = Directory::new();
    Roster::new(pool.clone(), d.root(m.root_id))
        .publish(&m)
        .await
        .unwrap();
    // Non-fixture disposable rows only. A roster check may run after activation,
    // but cannot make that activation or prove restore readiness itself.
    sqlx::query("UPDATE memory_item_store_state SET mode='read_only',paused=false,restore_ready=true,policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1").bind(m.identity.binding_id).execute(&pool).await.unwrap();
    let mut expected = fence();
    expected.policy_epochs = vec![2, 1, 1];
    expected.mode = Mode::ReadOnly;
    expected.paused = false;
    let root = d.root(m.root_id);
    let pin = RuntimePin::acquire(&root, &m.identity, &m.head().unwrap()).unwrap();
    drop(root); // The guard owns both directory and lock descriptors.
    let a = pin
        .admit(pool.begin().await.unwrap(), &expected)
        .await
        .unwrap();
    assert_eq!(a.head(), &m.head().unwrap());
    assert!(matches!(
        d.root(m.root_id).lock(true),
        Err(Error::Unavailable)
    ));
    a.commit().await.unwrap();
    assert!(d.root(m.root_id).lock(true).is_ok());
    let root = d.root(m.root_id);
    let mut wrong = m.identity.clone();
    wrong.authority_epoch += 1;
    assert!(matches!(
        RuntimePin::acquire(&root, &wrong, &m.head().unwrap()),
        Err(Error::Changed)
    ));
    let stale = RuntimePin::acquire(&root, &m.identity, &m.head().unwrap()).unwrap();
    assert!(matches!(
        stale.admit(pool.begin().await.unwrap(), &fence()).await,
        Err(Error::Changed)
    ));
}

#[tokio::test]
async fn distinct_service_credential_membership_and_commit_recheck_reject_revocation() {
    let m = manifest();
    let pool = target(&m).await;
    let d = Directory::new();
    let owner = grant(&pool, m.identity.binding_id, "owner").await;
    let Principal::ServiceCredential { id } = m.components[2].principal else {
        panic!("service expected")
    };
    let unlisted = Uuid::new_v4();
    for service in [id, unlisted] {
        sqlx::query("INSERT INTO memory_service_credentials(id,grant_id,token_hash,expires_at) VALUES($1,$2,$3,clock_timestamp()+interval '1 hour')").bind(service).bind(owner).bind(format!("synthetic-{service}")).execute(&pool).await.unwrap();
    }
    Roster::new(pool.clone(), d.root(m.root_id))
        .publish(&m)
        .await
        .unwrap();
    let root = d.root(m.root_id);
    let mut a = admission(&root, &pool, &m).await;
    assert_eq!(
        a.member(
            m.components[2].id,
            PrincipalEvidence::ServiceCredential {
                id: unlisted,
                grant_id: owner
            }
        )
        .await,
        Err(Error::Denied)
    );
    let admitted = a
        .member(
            m.components[2].id,
            PrincipalEvidence::ServiceCredential {
                id,
                grant_id: owner,
            },
        )
        .await
        .unwrap();
    assert_eq!(admitted.grant_id, Some(owner));
    sqlx::query("UPDATE memory_service_credentials SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(id)
        .execute(a.connection())
        .await
        .unwrap();
    assert_eq!(a.commit().await, Err(Error::Denied));
    // The verifier's failed commit rolls back the caller's own mutations.
    let revoked: bool = sqlx::query_scalar(
        "SELECT revoked_at IS NOT NULL FROM memory_service_credentials WHERE id=$1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(!revoked);
}

#[tokio::test]
async fn offline_requires_all_historical_grants_fenced_and_no_pending_reinstall() {
    let m = manifest();
    let pool = target(&m).await;
    let d = Directory::new();
    let (client, old, current) = enrolled(&pool, &m, true).await;
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(current)
        .execute(&pool)
        .await
        .unwrap();
    Roster::new(pool.clone(), d.root(m.root_id))
        .publish(&m)
        .await
        .unwrap();
    let root = d.root(m.root_id);
    let mut a = admission(&root, &pool, &m).await;
    assert_eq!(
        a.fenced_offline(m.components[3].id).await,
        Err(Error::Denied)
    );
    a.rollback().await.unwrap();
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(old)
        .execute(&pool)
        .await
        .unwrap();
    let mut a = admission(&root, &pool, &m).await;
    let proof = a.fenced_offline(m.components[3].id).await.unwrap();
    assert_eq!(proof.credential_history_count, 2);
    // Even an old generation pending install cannot count as safely offline.
    sqlx::query("INSERT INTO memory_client_commands(id,client_id,binding_id,actor_id,request_key,action,generation,fence) VALUES($1,$2,$3,$4,'synthetic','install',0,$5)").bind(Uuid::new_v4()).bind(client).bind(m.identity.binding_id).bind(Uuid::new_v4()).bind(json!(fence())).execute(a.connection()).await.unwrap();
    assert_eq!(a.commit().await, Err(Error::Denied));
    let mut a = admission(&root, &pool, &m).await;
    sqlx::query("INSERT INTO memory_client_commands(id,client_id,binding_id,actor_id,request_key,action,generation,fence) VALUES($1,$2,$3,$4,'synthetic-revoke','revoke',1,$5)").bind(Uuid::new_v4()).bind(client).bind(m.identity.binding_id).bind(Uuid::new_v4()).bind(json!(fence())).execute(a.connection()).await.unwrap();
    // Connectivity cannot revive already fenced credentials or require a fake
    // offline ACK. Retrying revocation cleanup is explicitly allowed.
    sqlx::query("UPDATE memory_clients SET online=true WHERE id=$1")
        .bind(client)
        .execute(a.connection())
        .await
        .unwrap();
    let observed = a.fenced_offline(m.components[3].id).await.unwrap();
    assert_eq!(observed.pending_revoke_commands, 1);
    a.commit().await.unwrap();
}

#[tokio::test]
async fn active_client_membership_pins_generation_and_rejects_an_unrecorded_grant() {
    let mut m = manifest();
    m.components[3].desired = Disposition::Active;
    let pool = target(&m).await;
    let d = Directory::new();
    let (client, old, current) = enrolled(&pool, &m, false).await;
    Roster::new(pool.clone(), d.root(m.root_id))
        .publish(&m)
        .await
        .unwrap();
    let root = d.root(m.root_id);
    let mut a = admission(&root, &pool, &m).await;
    assert_eq!(
        a.member(
            m.components[3].id,
            PrincipalEvidence::ClientCredential {
                client_id: client,
                grant_id: old
            }
        )
        .await,
        Err(Error::Denied)
    );
    let pin = a
        .member(
            m.components[3].id,
            PrincipalEvidence::ClientCredential {
                client_id: client,
                grant_id: current,
            },
        )
        .await
        .unwrap();
    assert_eq!(pin.client_generation, Some(1));
    sqlx::query("UPDATE memory_clients SET generation=generation+1 WHERE id=$1")
        .bind(client)
        .execute(a.connection())
        .await
        .unwrap();
    assert_eq!(a.commit().await, Err(Error::Changed));
    let mut a = admission(&root, &pool, &m).await;
    sqlx::query("DELETE FROM memory_client_credentials WHERE grant_id=$1")
        .bind(current)
        .execute(a.connection())
        .await
        .unwrap();
    assert_eq!(
        a.member(
            m.components[3].id,
            PrincipalEvidence::ClientCredential {
                client_id: client,
                grant_id: current
            }
        )
        .await,
        Err(Error::Changed)
    );
    a.rollback().await.unwrap();
}

#[tokio::test]
async fn runtime_role_requires_config_pin_and_sql_projection_cannot_replace_independent_head() {
    let mut m = manifest();
    let pool = target(&m).await;
    let d = Directory::new();
    let user: String = sqlx::query_scalar("SELECT current_user::text")
        .fetch_one(&pool)
        .await
        .unwrap();
    for c in &mut m.components[..2] {
        c.principal = Principal::DatabaseRole { name: user.clone() };
    }
    Roster::new(pool.clone(), d.root(m.root_id))
        .publish(&m)
        .await
        .unwrap();
    let root = d.root(m.root_id);
    let mut a = admission(&root, &pool, &m).await;
    assert_eq!(
        a.member(
            m.components[0].id,
            PrincipalEvidence::DatabaseRole {
                role: Role::Api,
                implementation_sha256: "a".repeat(64),
                configuration_sha256: "f".repeat(64)
            }
        )
        .await,
        Err(Error::Denied)
    );
    a.member(
        m.components[0].id,
        PrincipalEvidence::DatabaseRole {
            role: Role::Api,
            implementation_sha256: "a".repeat(64),
            configuration_sha256: "b".repeat(64),
        },
    )
    .await
    .unwrap();
    a.commit().await.unwrap();
    let mut fake = m.clone();
    fake.previous = Some(m.head().unwrap());
    fake.revision += 1;
    fake.publication_id = Uuid::new_v4();
    let h = fake.head().unwrap();
    sqlx::query("INSERT INTO memory_cutover_publications(binding_id,root_id,revision,publication_id,manifest_sha256,manifest) VALUES($1,$2,$3,$4,$5,$6)").bind(m.identity.binding_id).bind(h.root_id).bind(h.revision).bind(h.publication_id).bind(&h.manifest_sha256).bind(json!(fake)).execute(&pool).await.unwrap();
    sqlx::query(
        "UPDATE memory_cutover_rosters SET revision=$2,manifest_sha256=$3 WHERE binding_id=$1",
    )
    .bind(m.identity.binding_id)
    .bind(h.revision)
    .bind(&h.manifest_sha256)
    .execute(&pool)
    .await
    .unwrap();
    let pin = RuntimePin::acquire(&root, &m.identity, &m.head().unwrap()).unwrap();
    assert!(matches!(
        pin.admit(pool.begin().await.unwrap(), &fence()).await,
        Err(Error::Changed)
    ));
}

#[tokio::test]
async fn renamed_root_or_replaced_lock_cannot_commit_under_an_orphaned_pin() {
    for replace_directory in [true, false] {
        let m = manifest();
        let pool = target(&m).await;
        let d = Directory::new();
        let retained = Directory::new();
        Roster::new(pool.clone(), d.root(m.root_id))
            .publish(&m)
            .await
            .unwrap();
        let mut a = admission(&d.root(m.root_id), &pool, &m).await;
        sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1").bind(m.identity.binding_id).execute(a.connection()).await.unwrap();
        if replace_directory {
            fs::rename(&d.0, retained.0.join("old-root")).unwrap();
            fs::create_dir(&d.0).unwrap();
            fs::set_permissions(&d.0, fs::Permissions::from_mode(0o700)).unwrap();
        } else {
            fs::rename(d.0.join("lock"), retained.0.join("old-lock")).unwrap();
            fs::write(d.0.join("lock"), b"").unwrap();
            fs::set_permissions(d.0.join("lock"), fs::Permissions::from_mode(0o640)).unwrap();
        }
        assert_eq!(a.commit().await, Err(Error::Changed));
        let revision: i64 = sqlx::query_scalar(
            "SELECT snapshot_revision FROM memory_item_store_state WHERE binding_id=$1",
        )
        .bind(m.identity.binding_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(revision, 1);
    }
}

#[tokio::test]
async fn changed_external_head_or_sql_projection_rolls_back_the_exact_caller_transaction() {
    for change_external in [true, false] {
        let m = manifest();
        let pool = target(&m).await;
        let d = Directory::new();
        Roster::new(pool.clone(), d.root(m.root_id))
            .publish(&m)
            .await
            .unwrap();
        let mut a = admission(&d.root(m.root_id), &pool, &m).await;
        sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1").bind(m.identity.binding_id).execute(a.connection()).await.unwrap();
        let mut changed = m.clone();
        changed.previous = Some(m.head().unwrap());
        changed.revision += 1;
        changed.publication_id = Uuid::new_v4();
        let h = changed.head().unwrap();
        if change_external {
            // Simulate an operator ignoring the flock publication protocol.
            fs::write(d.0.join("head.json"), serde_json::to_vec(&h).unwrap()).unwrap();
        } else {
            sqlx::query("INSERT INTO memory_cutover_publications(binding_id,root_id,revision,publication_id,manifest_sha256,manifest) VALUES($1,$2,$3,$4,$5,$6)").bind(m.identity.binding_id).bind(h.root_id).bind(h.revision).bind(h.publication_id).bind(&h.manifest_sha256).bind(json!(changed)).execute(a.connection()).await.unwrap();
            sqlx::query("UPDATE memory_cutover_rosters SET revision=$2,manifest_sha256=$3 WHERE binding_id=$1").bind(m.identity.binding_id).bind(h.revision).bind(&h.manifest_sha256).execute(a.connection()).await.unwrap();
        }
        assert_eq!(a.commit().await, Err(Error::Changed));
        let revision: i64 = sqlx::query_scalar(
            "SELECT snapshot_revision FROM memory_item_store_state WHERE binding_id=$1",
        )
        .bind(m.identity.binding_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(revision, 1);
    }
}

#[tokio::test]
async fn private_custody_transfer_holds_pin_through_commit_and_rejects_another_transaction() {
    let m = manifest();
    let pool = target(&m).await;
    let d = Directory::new();
    Roster::new(pool.clone(), d.root(m.root_id))
        .publish(&m)
        .await
        .unwrap();
    let a = admission(&d.root(m.root_id), &pool, &m).await;
    let (mut tx, checks) = a.into_access_parts();
    assert!(matches!(
        d.root(m.root_id).lock(true),
        Err(Error::Unavailable)
    ));
    let mut different = pool.begin().await.unwrap();
    assert_eq!(checks.recheck(&mut different).await, Err(Error::Changed));
    different.rollback().await.unwrap();
    checks.recheck(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    assert!(matches!(
        d.root(m.root_id).lock(true),
        Err(Error::Unavailable)
    ));
    drop(checks);
    assert!(d.root(m.root_id).lock(true).is_ok());
}

#[tokio::test]
async fn store_access_commit_rechecks_transferred_roster_custody_before_committing() {
    use crate::memory::store::items::{Access, Error as StoreError};
    use memory_protocol::memory::{ActorKind, Scope};
    let m = manifest();
    let pool = target(&m).await;
    let d = Directory::new();
    let owner = grant(&pool, m.identity.binding_id, "owner").await;
    let actor: Uuid = sqlx::query_scalar("SELECT actor_id FROM memory_facade_grants WHERE id=$1")
        .bind(owner)
        .fetch_one(&pool)
        .await
        .unwrap();
    let repository: Uuid =
        sqlx::query_scalar("SELECT repository_id FROM memory_facade_bindings WHERE id=$1")
            .bind(m.identity.binding_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    Roster::new(pool.clone(), d.root(m.root_id))
        .publish(&m)
        .await
        .unwrap();
    let admitted = admission(&d.root(m.root_id), &pool, &m).await;
    let (tx, checks) = admitted.into_access_parts();
    // Test-only custody injection: no production constructor exists or is added.
    let mut access = Access {
        business: None,
        tx,
        runtime_checks: Some(checks),
        purpose: crate::memory::store::items::AccessPurpose::Ordinary,
        snapshot: 1,
        secret: Uuid::new_v4(),
        deadline: None,
        fence: fence(),
        scope: Scope {
            tenant_id: m.identity.tenant_id,
            actor_id: actor,
            installation_id: m.identity.installation_id,
            authority_id: m.identity.authority_id,
            authority_epoch: m.identity.authority_epoch,
            binding_id: m.identity.binding_id,
            binding_revision: m.identity.binding_revision,
            repository_id: Some(repository),
            scope_type: "project".into(),
            upstream_owner_id: "synthetic".into(),
            upstream_project_id: "synthetic".into(),
            actor_kind: ActorKind::Owner,
            grant_revision: 1,
            capabilities: vec!["recall".into()],
            sensitivities: vec!["internal".into()],
            read_only: true,
        },
    };
    sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1").bind(m.identity.binding_id).execute(&mut *access.tx).await.unwrap();
    assert!(matches!(
        d.root(m.root_id).lock(true),
        Err(Error::Unavailable)
    ));
    let mut changed = m.clone();
    changed.previous = Some(m.head().unwrap());
    changed.revision += 1;
    changed.publication_id = Uuid::new_v4();
    fs::write(
        d.0.join("head.json"),
        serde_json::to_vec(&changed.head().unwrap()).unwrap(),
    )
    .unwrap();
    assert_eq!(access.commit().await, Err(StoreError::Conflict));
    let revision: i64 = sqlx::query_scalar(
        "SELECT snapshot_revision FROM memory_item_store_state WHERE binding_id=$1",
    )
    .bind(m.identity.binding_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(revision, 1);
}
