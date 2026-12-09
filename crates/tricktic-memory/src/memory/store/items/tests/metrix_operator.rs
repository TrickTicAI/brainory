use super::*;
use crate::memory::{
    control_plane::cutover_roster as roster,
    runtime_authority::RuntimeAuthority,
    store::items::metrix::{operator::*, *},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::Arc,
};

struct Setup {
    f: Fixture,
    plan: Manifest,
    raw: String,
    archive: Vec<u8>,
    plans: Vec<Value>,
    manifest: roster::Manifest,
    directory: PathBuf,
    role: String,
}
impl Drop for Setup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}
impl Setup {
    async fn new() -> Self {
        let (mut f, mut plan, raw) = super::metrix::setup().await;
        f.scope.upstream_owner_id = format!("operator-fixture-{}", Uuid::new_v4());
        sqlx::query("UPDATE memory_facade_accounts SET upstream_owner_id=$2 WHERE id=$1")
            .bind(f.scope.tenant_id)
            .bind(&f.scope.upstream_owner_id)
            .execute(&f.store.pool)
            .await
            .unwrap();
        plan.mapping.source_owner = f.scope.upstream_owner_id.clone();
        f.scope.scope_type = "global_user".into();
        f.scope.upstream_project_id = f.scope.upstream_owner_id.clone();
        f.scope.repository_id = None;
        sqlx::query("UPDATE memory_facade_bindings SET scope_type='global_user',upstream_project_id=$2,repository_id=NULL WHERE id=$1")
            .bind(f.scope.binding_id).bind(&f.scope.upstream_owner_id).execute(&f.store.pool).await.unwrap();
        plan.mapping.source_scope_type = f.scope.scope_type.clone();
        plan.mapping.source_scope_id = f.scope.upstream_owner_id.clone();
        plan.mapping.target_repository = None;
        let mut group: Value = serde_json::from_str(&raw).unwrap();
        let lineage = crate::memory::store::items::metrix::stable_id(
            "lineage",
            &f.scope.upstream_owner_id,
            &f.record.id,
        );
        plan.groups[0].lineage_id = lineage;
        group["lineage_id"] = serde_json::json!(lineage);
        group["items"][0]["record"]["lineage_id"] = serde_json::json!(lineage);
        for source in group["items"][0]["sources"].as_array_mut().unwrap() {
            source["incarnation_id"] =
                serde_json::json!(crate::memory::store::items::metrix::stable_id(
                    "source",
                    &f.scope.upstream_owner_id,
                    source["id"].as_str().unwrap()
                ));
        }
        group["items"][0]["record"]["scope_type"] = "global_user".into();
        group["items"][0]["record"]["scope_id"] = f.scope.upstream_owner_id.clone().into();
        group["items"][0]["record"]["applicability"] =
            serde_json::json!({"kind":"owner_preference"});
        let raw = serde_json::to_string(&group).unwrap();
        plan.groups[0].sha256 = hex::encode(sha2::Sha256::digest(raw.as_bytes()));
        f.scope.sensitivities.push("sensitive".into());
        f.scope.grant_revision=sqlx::query_scalar("UPDATE memory_facade_grants SET sensitivities=$2,revision=revision+1 WHERE id=$1 RETURNING revision")
            .bind(f.grant).bind(&f.scope.sensitivities).fetch_one(&f.store.pool).await.unwrap();
        sqlx::query("UPDATE memory_item_store_state SET fixture_only=false,restore_ready=false WHERE binding_id=$1")
            .bind(f.scope.binding_id).execute(&f.store.pool).await.unwrap();
        let archive = serde_json::to_vec(&serde_json::json!({
            "contract_version":"tricktic.memory.metrix_archive.v1", "source_head":SOURCE_HEAD,
            "snapshot_id":plan.snapshot_id,"inventory_sha256":"d".repeat(64),
            "mode":"owned_fixture", "production_ready":false,"relations":{}
        }))
        .unwrap();
        plan.source_manifest_sha256 = hex::encode(sha2::Sha256::digest(&archive));
        plan.deletions.push(Deletion {
            object_type: "memory_item".into(),
            object_id: "synthetic-deleted-before-copy".into(),
            audit_id: format!("synthetic-audit-{}", Uuid::new_v4()),
            deleted_at: "2026-10-01T00:00:00Z".into(),
        });
        let role: String = sqlx::query_scalar("SELECT current_user::text")
            .fetch_one(&f.store.pool)
            .await
            .unwrap();
        let components = [roster::Role::Api, roster::Role::Worker, roster::Role::Ade]
            .into_iter()
            .map(|role_kind| roster::Component {
                id: Uuid::new_v4(),
                role: role_kind,
                principal: if role_kind == roster::Role::Ade {
                    roster::Principal::ServiceCredential { id: Uuid::new_v4() }
                } else {
                    roster::Principal::DatabaseRole { name: role.clone() }
                },
                desired: roster::Disposition::Active,
                implementation_sha256: "a".repeat(64),
                configuration_sha256: "b".repeat(64),
                native_paths: BTreeSet::new(),
            })
            .collect();
        let manifest = roster::Manifest {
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
                origin: "http://127.0.0.1:1".into(),
            },
            components,
        };
        let directory = std::env::temp_dir().join(format!("mem03-import-test-{}", Uuid::new_v4()));
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        let mut plans = vec![serde_json::to_value(&plan).unwrap()];
        for version in [
            candidates::VERSION,
            graph::VERSION,
            feedback::VERSION,
            quality::VERSION,
            references::VERSION,
            standalone::VERSION,
        ] {
            let mut p = serde_json::to_value(&plan).unwrap();
            p.as_object_mut().unwrap().remove("deletions");
            p["contract_version"] = version.into();
            if version == candidates::VERSION {
                p["groups"] = serde_json::json!([]);
            } else {
                p.as_object_mut().unwrap().remove("groups");
                p["rows"] = serde_json::json!([]);
            }
            if version == graph::VERSION {
                p["native_import_complete"] = false.into();
            }
            plans.push(p);
        }
        let s = Self {
            f,
            plan,
            raw,
            archive,
            plans,
            manifest,
            directory,
            role,
        };
        roster::Roster::new(s.f.store.pool.clone(), s.root())
            .publish(&s.manifest)
            .await
            .unwrap();
        s
    }
    fn root(&self) -> roster::Root {
        // SAFETY: geteuid has no preconditions.
        roster::Root::open(
            &self.directory,
            unsafe { libc::geteuid() },
            self.manifest.root_id,
        )
        .unwrap()
    }
    fn authority(&self) -> ImportAuthority {
        ImportAuthority {
            root: Arc::new(self.root()),
            identity: self.manifest.identity.clone(),
            head: self.manifest.head().unwrap(),
            database_role: self.role.clone(),
            grant_id: self.f.grant,
        }
    }
    fn pins(&self) -> ImportPins {
        ImportPins {
            archive_manifest_sha256: self.plan.source_manifest_sha256.clone(),
            inventory_sha256: "d".repeat(64),
            source_snapshot_sha256: None,
            snapshot_id: self.plan.snapshot_id,
            plans: self
                .plans
                .iter()
                .map(|p| {
                    (
                        p["contract_version"].as_str().unwrap().into(),
                        plan_digest(p).unwrap(),
                    )
                })
                .collect::<BTreeMap<_, _>>(),
        }
    }
    fn config(&self) -> ClosedImport {
        ClosedImport::new(
            self.authority(),
            self.pins(),
            &self.archive,
            self.plans.clone(),
        )
        .unwrap()
    }
    fn store(&self) -> ItemStore {
        RuntimeAuthority::closed_import(self.f.store.pool.clone(), self.config()).store()
    }
    async fn complete(&self, store: &ItemStore) {
        let (s, f) = (&self.f.scope, &self.f.fence);
        store.begin_metrix_import(s, f, &self.plan).await.unwrap();
        store
            .import_metrix_group(s, f, &self.plan, &self.raw)
            .await
            .unwrap();
        store
            .import_metrix_group(s, f, &self.plan, &self.raw)
            .await
            .unwrap();
        store.finish_metrix_import(s, f, &self.plan).await.unwrap();
        macro_rules! family {
            ($index:expr,$begin:ident,$finish:ident) => {{
                let p = serde_json::from_value(self.plans[$index].clone()).unwrap();
                store.$begin(s, f, &p).await.unwrap();
                store.$finish(s, f, &p).await.unwrap();
            }};
        }
        family!(1, begin_metrix_candidates, finish_metrix_candidates);
        family!(2, begin_metrix_graph, finish_metrix_graph);
        family!(3, begin_metrix_feedback, finish_metrix_feedback);
        family!(
            4,
            begin_metrix_quality_history,
            finish_metrix_quality_history
        );
        family!(
            5,
            begin_metrix_reference_history,
            finish_metrix_reference_history
        );
        family!(
            6,
            begin_metrix_standalone_history,
            finish_metrix_standalone_history
        );
    }
}
use sha2::Digest;

#[tokio::test]
async fn inactive_operator_import_replays_and_reconciles_without_serving() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let s = Setup::new().await;
    let store = s.store();
    assert!(!store.context().enabled());
    assert!(!store.context().is_closed_preparation());
    assert!(store
        .reconcile_closed_import(&s.f.scope, &s.f.fence, [s.raw.clone()])
        .await
        .is_err());
    s.complete(&store).await;
    let receipt = store
        .reconcile_closed_import(&s.f.scope, &s.f.fence, [s.raw.clone()])
        .await
        .unwrap();
    assert_eq!(receipt.native_families_verified, 7);
    assert_eq!(receipt.preserved_tombstones, 1);
    assert!(
        !receipt.production_ready
            && !receipt.restore_authorized
            && !receipt.archive_census_verified
            && !receipt.independent_latest_deletion_verified
            && receipt.barrier_remains_closed
    );
    assert!(matches!(
        store
            .access(&s.f.scope, &s.f.fence, "memory.manage_content", true)
            .await,
        Err(Error::Unavailable)
    ));
    let state:(bool,bool,bool,String)=sqlx::query_as("SELECT fixture_only,restore_ready,paused,mode FROM memory_item_store_state WHERE binding_id=$1")
        .bind(s.f.scope.binding_id).fetch_one(&store.pool).await.unwrap();
    assert_eq!(state, (false, false, true, "off".into()));
    // Complete receipts cannot hide changed/restored history boundaries.
    // A self-reference satisfies the FK while deliberately corrupting the
    // imported history; reconciliation must detect it, not a setup SQL error.
    sqlx::query("UPDATE memory_item_versions SET recorded_until=greatest(clock_timestamp(),recorded_from),is_latest=false,successor_id=id WHERE binding_id=$1")
        .bind(s.f.scope.binding_id).execute(&store.pool).await.unwrap();
    assert!(store
        .reconcile_closed_import(&s.f.scope, &s.f.fence, [s.raw.clone()])
        .await
        .is_err());
}

#[tokio::test]
async fn operator_import_rejects_input_pins_wrong_grant_role_phase_and_stale_head() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let s = Setup::new().await;
    let mut changed = s.archive.clone();
    changed.push(b' ');
    assert!(ClosedImport::new(s.authority(), s.pins(), &changed, s.plans.clone()).is_err());
    let mut pins = s.pins();
    pins.snapshot_id = Uuid::new_v4();
    assert!(ClosedImport::new(s.authority(), pins, &s.archive, s.plans.clone()).is_err());
    let mut unknown = s.plans.clone();
    unknown[1]["contract_version"] = "unknown.family".into();
    assert!(ClosedImport::new(s.authority(), s.pins(), &s.archive, unknown).is_err());
    for wrong_role in [true, false] {
        let mut authority = s.authority();
        if wrong_role {
            authority.database_role = "not_this_operator".into();
        } else {
            authority.grant_id = Uuid::new_v4();
        }
        let context = RuntimeAuthority::closed_import(
            s.f.store.pool.clone(),
            ClosedImport::new(authority, s.pins(), &s.archive, s.plans.clone()).unwrap(),
        );
        assert!(context
            .store()
            .begin_metrix_import(&s.f.scope, &s.f.fence, &s.plan)
            .await
            .is_err());
    }
    let store = s.store();
    let mut plan = s.plan.clone();
    plan.groups[0].sha256 = "0".repeat(64);
    assert!(store
        .begin_metrix_import(&s.f.scope, &s.f.fence, &plan)
        .await
        .is_err());
    sqlx::query("UPDATE memory_item_store_state SET restore_ready=true WHERE binding_id=$1")
        .bind(s.f.scope.binding_id)
        .execute(&store.pool)
        .await
        .unwrap();
    assert!(store
        .begin_metrix_import(&s.f.scope, &s.f.fence, &s.plan)
        .await
        .is_err());
    sqlx::query("UPDATE memory_item_store_state SET restore_ready=false WHERE binding_id=$1")
        .bind(s.f.scope.binding_id)
        .execute(&store.pool)
        .await
        .unwrap();
    let mut next = s.manifest.clone();
    next.previous = Some(next.head().unwrap());
    next.revision += 1;
    next.publication_id = Uuid::new_v4();
    roster::Roster::new(store.pool.clone(), s.root())
        .publish(&next)
        .await
        .unwrap();
    assert!(matches!(
        store
            .begin_metrix_import(&s.f.scope, &s.f.fence, &s.plan)
            .await,
        Err(Error::Conflict)
    ));
}

#[tokio::test]
async fn operator_import_retains_phase_and_external_pin_until_commit() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    for open_restore in [true, false] {
        let s = Setup::new().await;
        let store = s.store();
        let mut access = store
            .migration_access(&s.f.scope, &s.f.fence, &s.plan)
            .await
            .unwrap();
        access.advance().await.unwrap();
        if open_restore {
            sqlx::query(
                "UPDATE memory_item_store_state SET restore_ready=true WHERE binding_id=$1",
            )
            .bind(s.f.scope.binding_id)
            .execute(&mut *access.tx)
            .await
            .unwrap();
        } else {
            let mut next = s.manifest.clone();
            next.previous = Some(next.head().unwrap());
            next.revision += 1;
            next.publication_id = Uuid::new_v4();
            fs::write(
                s.directory.join("head.json"),
                serde_json::to_vec(&next.head().unwrap()).unwrap(),
            )
            .unwrap();
        }
        assert_eq!(
            access.commit().await,
            Err(if open_restore {
                Error::Denied
            } else {
                Error::Conflict
            })
        );
        let state: (i64,bool) = sqlx::query_as("SELECT snapshot_revision,restore_ready FROM memory_item_store_state WHERE binding_id=$1")
            .bind(s.f.scope.binding_id).fetch_one(&store.pool).await.unwrap();
        assert_eq!(state, (1, false));
    }
}
#[path = "metrix_operator_generation.rs"]
mod generation;
