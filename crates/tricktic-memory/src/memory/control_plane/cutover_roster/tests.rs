use super::*;
use memory_protocol::Uuid;
use std::{
    collections::BTreeSet,
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    path::PathBuf,
};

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
fn next(previous: &Manifest) -> Manifest {
    let mut value = previous.clone();
    value.revision += 1;
    value.publication_id = Uuid::new_v4();
    value.previous = Some(previous.head().unwrap());
    value
}
#[test]
fn roster_digest_is_order_independent_but_pins_all_desired_membership() {
    let original = manifest();
    let mut changed = original.clone();
    changed.components.reverse();
    assert_eq!(original.head().unwrap(), changed.head().unwrap());
    changed.components[0].desired = Disposition::Active;
    assert_ne!(original.head().unwrap(), changed.head().unwrap());
    let mut json = serde_json::to_value(&original).unwrap();
    json["complete"] = true.into();
    assert!(Manifest::decode(&serde_json::to_vec(&json).unwrap()).is_err());
    let mut duplicate = original.clone();
    duplicate.components.push(duplicate.components[0].clone());
    assert_eq!(duplicate.head(), Err(Error::Invalid));
}
#[test]
fn external_head_cas_retry_and_conflicting_publications_are_atomic() {
    let d = Directory::new();
    let first = manifest();
    let root = d.root(first.root_id);
    let guard = root.lock(true).unwrap();
    let head = guard.advance(&first).unwrap();
    assert_eq!(guard.advance(&first).unwrap(), head);
    let second = next(&first);
    let second_head = guard.advance(&second).unwrap();
    assert_eq!(guard.advance(&first), Err(Error::Changed));
    let mut conflict = second.clone();
    conflict.components[0].configuration_sha256 = "e".repeat(64);
    assert_eq!(guard.advance(&conflict), Err(Error::Changed));
    assert_eq!(guard.head().unwrap(), Some(second_head));
    assert_eq!(guard.manifest(&head).unwrap().head().unwrap(), head);
    let concurrent = d.root(first.root_id);
    assert!(matches!(concurrent.lock(true), Err(Error::Unavailable)));
    assert!(matches!(concurrent.lock(false), Err(Error::Unavailable)));
    drop(guard);
    fs::remove_file(d.0.join("head.json")).unwrap();
    assert_eq!(root.lock(false).unwrap().head(), Err(Error::Changed));
}
#[test]
fn immutable_artifact_before_head_crash_resumes_only_exact_content() {
    let d = Directory::new();
    let first = manifest();
    let root = d.root(first.root_id);
    let path = d.0.join("revision-00000000000000000001.json");
    fs::write(&path, first.canonical().unwrap()).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let guard = root.lock(true).unwrap();
    let mut conflict = first.clone();
    conflict.publication_id = Uuid::new_v4();
    assert_eq!(guard.advance(&conflict), Err(Error::Changed));
    assert_eq!(guard.advance(&first).unwrap(), first.head().unwrap());
}
#[test]
fn root_files_reject_links_permissions_and_replaced_path() {
    let d = Directory::new();
    let first = manifest();
    let root = d.root(first.root_id);
    {
        root.lock(true).unwrap().advance(&first).unwrap();
    }
    let head = d.0.join("head.json");
    fs::hard_link(&head, d.0.join("hard-link")).unwrap();
    assert_eq!(root.lock(false).unwrap().head(), Err(Error::Denied));
    fs::remove_file(d.0.join("hard-link")).unwrap();
    fs::set_permissions(&head, fs::Permissions::from_mode(0o660)).unwrap();
    assert_eq!(root.lock(false).unwrap().head(), Err(Error::Denied));
    fs::set_permissions(&head, fs::Permissions::from_mode(0o600)).unwrap();
    fs::rename(&head, d.0.join("saved-head")).unwrap();
    symlink("saved-head", &head).unwrap();
    assert!(root.lock(false).unwrap().head().is_err());
    let holder = Directory::new();
    let alias = holder.0.join("alias");
    symlink(&d.0, &alias).unwrap();
    // SAFETY: geteuid has no preconditions.
    assert!(Root::open(&alias, unsafe { libc::geteuid() }, first.root_id).is_err());
    let saved = holder.0.join("saved-root");
    fs::rename(&d.0, &saved).unwrap();
    fs::create_dir(&d.0).unwrap();
    fs::set_permissions(&d.0, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(root.lock(false), Err(Error::Changed)));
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
#[tokio::test]
async fn inactive_nonfixture_publication_retries_and_inspects_without_blessing_desired_state() {
    let first = manifest();
    let pool = target(&first).await;
    let d = Directory::new();
    let roster = Roster::new(pool.clone(), d.root(first.root_id));
    let receipt = roster.publish(&first).await.unwrap();
    assert!(receipt.projection_verified);
    assert!(!receipt.inventory_complete && !receipt.production_ready);
    assert_eq!(
        roster.publish(&first).await.unwrap().publication,
        receipt.publication
    );
    let second = next(&first);
    let latest = roster.publish(&second).await.unwrap();
    let old = roster.publish(&first).await.unwrap();
    assert_eq!(old.current, latest.current);
    assert_eq!(old.publication, receipt.publication);
    let status = roster.inspect().await.unwrap();
    assert_eq!(status.desired_fenced_offline, 1);
    assert!(
        !status.active_acknowledgements_verified
            && !status.offline_fencing_verified
            && !status.inventory_complete
            && !status.production_ready
    );
    let unchanged:bool = sqlx::query_scalar("SELECT NOT fixture_only AND mode='off' AND paused AND NOT restore_ready FROM memory_item_store_state WHERE binding_id=$1")
        .bind(first.identity.binding_id).fetch_one(&pool).await.unwrap();
    assert!(unchanged);
}
#[tokio::test]
async fn independent_pin_ahead_of_sql_stays_closed_until_exact_publication_replay() {
    let first = manifest();
    let pool = target(&first).await;
    let d = Directory::new();
    let root = d.root(first.root_id);
    {
        root.lock(true).unwrap().advance(&first).unwrap();
    }
    let roster = Roster::new(pool.clone(), root);
    assert!(matches!(roster.inspect().await, Err(Error::Changed)));
    let mut conflict = first.clone();
    conflict.components[0].configuration_sha256 = "f".repeat(64);
    assert!(roster.publish(&conflict).await.is_err());
    assert!(roster.publish(&first).await.unwrap().projection_verified);
    let second = next(&first);
    {
        d.root(first.root_id)
            .lock(true)
            .unwrap()
            .advance(&second)
            .unwrap();
    }
    assert!(matches!(roster.inspect().await, Err(Error::Changed)));
    assert!(roster.publish(&second).await.unwrap().projection_verified);
}
#[tokio::test]
async fn projection_tampering_and_wrong_target_state_never_manufacture_authority() {
    let first = manifest();
    let pool = target(&first).await;
    let d = Directory::new();
    let roster = Roster::new(pool.clone(), d.root(first.root_id));
    roster.publish(&first).await.unwrap();
    assert!(sqlx::query(
        "UPDATE memory_cutover_publications SET manifest='{}' WHERE binding_id=$1"
    )
    .bind(first.identity.binding_id)
    .execute(&pool)
    .await
    .is_err());
    // Even a SQL writer able to append a different projection cannot change
    // the independent filesystem head or make the read-only inspector accept it.
    let fake = next(&first);
    let h = fake.head().unwrap();
    sqlx::query("INSERT INTO memory_cutover_publications(binding_id,root_id,revision,publication_id,manifest_sha256,manifest) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(first.identity.binding_id).bind(h.root_id).bind(h.revision).bind(h.publication_id).bind(&h.manifest_sha256).bind(serde_json::to_value(&fake).unwrap()).execute(&pool).await.unwrap();
    sqlx::query(
        "UPDATE memory_cutover_rosters SET revision=$2,manifest_sha256=$3 WHERE binding_id=$1",
    )
    .bind(first.identity.binding_id)
    .bind(h.revision)
    .bind(&h.manifest_sha256)
    .execute(&pool)
    .await
    .unwrap();
    assert!(matches!(roster.inspect().await, Err(Error::Changed)));
    let different = manifest();
    let other_pool = target(&different).await;
    let other_dir = Directory::new();
    sqlx::query("UPDATE memory_item_store_state SET fixture_only=true WHERE binding_id=$1")
        .bind(different.identity.binding_id)
        .execute(&other_pool)
        .await
        .unwrap();
    let other = Roster::new(other_pool, other_dir.root(different.root_id));
    assert!(matches!(
        other.publish(&different).await,
        Err(Error::Denied)
    ));
    assert!(!other_dir.0.join("head.json").exists());
}
