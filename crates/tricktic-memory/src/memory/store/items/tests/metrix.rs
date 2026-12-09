use super::*;
use crate::memory::store::items::metrix::{GroupReceipt, Manifest, Mapping, SOURCE_HEAD, VERSION};
use sha2::{Digest, Sha256};

#[test]
fn identity_unicode_vector_matches_python_utf8_uuid_v5() {
    assert_eq!(
        super::super::metrix::stable_id("lineage", "owner_é", "mem_😀").to_string(),
        "065660ca-6bb7-5ec4-8fc6-4d5c0ae53dde"
    );
}

pub(super) async fn setup() -> (Fixture, Manifest, String) {
    let mut f = empty_fixture().await;
    sqlx::query("UPDATE memory_item_store_state SET mode='off',paused=true,policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.store.pool)
        .await
        .unwrap();
    f.fence.mode = Mode::Off;
    f.fence.paused = true;
    f.fence.policy_epochs = vec![2, 1, 1];
    f.record.policy_epochs = f.fence.policy_epochs.clone();
    f.record.id = format!("mem_{}", Uuid::new_v4());
    f.record.provenance_completeness = Completeness::Verified;
    f.record.lineage_id =
        super::super::metrix::stable_id("lineage", &f.scope.upstream_owner_id, &f.record.id);
    f.record.extensions.insert(
        "metrix_source_sha256".into(),
        Value::String(hex::encode(Sha256::digest(b"synthetic source row"))),
    );
    let mut v = version(f.record.clone());
    v.sources[0].incarnation_id =
        super::super::metrix::stable_id("source", &f.scope.upstream_owner_id, &v.sources[0].id);
    let raw =
        serde_json::to_string(&serde_json::json!({"lineage_id":f.record.lineage_id,"items":[v]}))
            .unwrap();
    let plan = Manifest {
        contract_version: VERSION.into(),
        source_head: SOURCE_HEAD.into(),
        source_manifest_sha256: "b".repeat(64),
        snapshot_id: Uuid::new_v4(),
        production_ready: false,
        deletions: vec![],
        mapping: Mapping {
            source_owner: f.scope.upstream_owner_id.clone(),
            source_scope_type: f.scope.scope_type.clone(),
            source_scope_id: f.scope.upstream_project_id.clone(),
            target_tenant: f.scope.tenant_id,
            target_binding: f.scope.binding_id,
            target_repository: f.scope.repository_id,
            policy_epochs: f.fence.policy_epochs.clone(),
        },
        groups: vec![GroupReceipt {
            lineage_id: f.record.lineage_id,
            sha256: hex::encode(Sha256::digest(raw.as_bytes())),
            versions: 1,
        }],
    };
    (f, plan, raw)
}

#[tokio::test]
async fn native_import_resumes_exact_groups_and_never_activates_target() {
    let (f, plan, raw) = setup().await;
    f.store
        .begin_metrix_import(&f.scope, &f.fence, &plan)
        .await
        .unwrap();
    assert_eq!(
        f.store
            .finish_metrix_import(&f.scope, &f.fence, &plan)
            .await
            .unwrap_err(),
        Error::Incomplete
    );
    f.store
        .import_metrix_group(&f.scope, &f.fence, &plan, &raw)
        .await
        .unwrap();
    // Lost process/response: a new store replays the committed group exactly.
    let restarted = ItemStore::new(f.store.pool.clone(), AuthoritySelection::OwnedFixture);
    restarted
        .begin_metrix_import(&f.scope, &f.fence, &plan)
        .await
        .unwrap();
    restarted
        .import_metrix_group(&f.scope, &f.fence, &plan, &raw)
        .await
        .unwrap();
    restarted
        .finish_metrix_import(&f.scope, &f.fence, &plan)
        .await
        .unwrap();
    restarted
        .finish_metrix_import(&f.scope, &f.fence, &plan)
        .await
        .unwrap();
    let state:(String,bool,i64)=sqlx::query_as("SELECT mode,paused,(SELECT count(*) FROM memory_item_versions WHERE binding_id=$1) FROM memory_item_store_state WHERE binding_id=$1")
        .bind(f.scope.binding_id).fetch_one(&f.store.pool).await.unwrap();
    assert_eq!(state, ("off".into(), true, 1));
}

#[tokio::test]
async fn native_import_rejects_changed_manifest_scope_fence_and_payload() {
    let (f, plan, raw) = setup().await;
    f.store
        .begin_metrix_import(&f.scope, &f.fence, &plan)
        .await
        .unwrap();
    let mut changed = plan.clone();
    changed.snapshot_id = Uuid::new_v4();
    assert_eq!(
        f.store
            .begin_metrix_import(&f.scope, &f.fence, &changed)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    changed = plan.clone();
    changed.mapping.source_owner = "unrelated".into();
    assert_eq!(
        f.store
            .begin_metrix_import(&f.scope, &f.fence, &changed)
            .await
            .unwrap_err(),
        Error::Invalid
    );
    changed = plan.clone();
    changed.mapping.target_repository = None;
    let mut unbound = f.scope.clone();
    unbound.repository_id = None;
    assert_eq!(
        f.store
            .begin_metrix_import(&unbound, &f.fence, &changed)
            .await
            .unwrap_err(),
        Error::Invalid
    );
    assert_eq!(
        f.store
            .import_metrix_group(&f.scope, &f.fence, &plan, &(raw.clone() + " "))
            .await
            .unwrap_err(),
        Error::Invalid
    );
    let mut fence = f.fence.clone();
    fence.mode = Mode::Learn;
    assert_eq!(
        f.store
            .begin_metrix_import(&f.scope, &fence, &plan)
            .await
            .unwrap_err(),
        Error::Denied
    );
    sqlx::query("UPDATE memory_item_store_state SET permission_revision=permission_revision+1 WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.store.pool).await.unwrap();
    assert_eq!(
        f.store
            .import_metrix_group(&f.scope, &f.fence, &plan, &raw)
            .await
            .unwrap_err(),
        Error::Conflict
    );
}

#[tokio::test]
async fn native_import_validates_closed_lineage_atomically_even_with_matching_hash() {
    let (f, mut plan, raw) = setup().await;
    let mut group: Value = serde_json::from_str(&raw).unwrap();
    group["items"][0]["record"]["predecessor_id"] = Value::String("missing-history".into());
    let raw = serde_json::to_string(&group).unwrap();
    plan.groups[0].sha256 = hex::encode(Sha256::digest(raw.as_bytes()));
    f.store
        .begin_metrix_import(&f.scope, &f.fence, &plan)
        .await
        .unwrap();
    assert_eq!(
        f.store
            .import_metrix_group(&f.scope, &f.fence, &plan, &raw)
            .await
            .unwrap_err(),
        Error::Invalid
    );
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_item_versions WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.store.pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn native_import_retry_cannot_resurrect_erased_history() {
    let (mut f, plan, raw) = setup().await;
    f.store
        .begin_metrix_import(&f.scope, &f.fence, &plan)
        .await
        .unwrap();
    f.store
        .import_metrix_group(&f.scope, &f.fence, &plan, &raw)
        .await
        .unwrap();
    let selector = family::Selector::Item {
        id: f.record.id.clone(),
    };
    let preview = f
        .store
        .preview_erasure(&f.scope, &f.fence, selector.clone())
        .await
        .unwrap();
    let job = Uuid::new_v4();
    f.store
        .fence(
            &f.scope,
            &f.fence,
            selector,
            Confirmation {
                preview_id: preview.id,
                digest: preview.digest,
            },
            job,
            1,
        )
        .await
        .unwrap();
    f.fence.deletion_watermark = 1;
    f.store
        .erase_batch(&f.scope, &f.fence, job, 200)
        .await
        .unwrap();
    assert_eq!(
        f.store
            .import_metrix_group(&f.scope, &f.fence, &plan, &raw)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    assert_eq!(
        f.store
            .finish_metrix_import(&f.scope, &f.fence, &plan)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    let payloads: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_item_versions WHERE binding_id=$1 AND payload IS NOT NULL",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&f.store.pool)
    .await
    .unwrap();
    assert_eq!(payloads, 0);
    let saved: Value =
        sqlx::query_scalar("SELECT manifest FROM memory_metrix_imports WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.store.pool)
            .await
            .unwrap();
    assert_eq!(saved, serde_json::json!({"invalidated":true}));
    let digest: String =
        sqlx::query_scalar("SELECT sha256 FROM memory_metrix_import_groups WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.store.pool)
            .await
            .unwrap();
    assert_eq!(digest, "0".repeat(64));
}

#[tokio::test]
async fn native_import_retry_cannot_overwrite_target_curation() {
    let (f, plan, raw) = setup().await;
    f.store
        .begin_metrix_import(&f.scope, &f.fence, &plan)
        .await
        .unwrap();
    f.store
        .import_metrix_group(&f.scope, &f.fence, &plan, &raw)
        .await
        .unwrap();
    f.store
        .finish_metrix_import(&f.scope, &f.fence, &plan)
        .await
        .unwrap();
    let changed = perform(&f, "after-import", edit(&f.record)).await.unwrap();
    let original = f
        .store
        .detail(&f.scope, &f.fence, &f.record.id)
        .await
        .unwrap();
    assert!(original
        .record
        .extensions
        .contains_key("metrix_source_sha256"));
    let corrected = f
        .store
        .detail(&f.scope, &f.fence, &changed.item_id)
        .await
        .unwrap();
    assert!(!corrected
        .record
        .extensions
        .contains_key("metrix_source_sha256"));
    assert_eq!(
        f.store
            .import_metrix_group(&f.scope, &f.fence, &plan, &raw)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    assert_eq!(
        f.store
            .finish_metrix_import(&f.scope, &f.fence, &plan)
            .await
            .unwrap_err(),
        Error::Incomplete
    );
    assert_eq!(
        f.store
            .detail(&f.scope, &f.fence, &changed.item_id)
            .await
            .unwrap()
            .record
            .content,
        "Owner corrected synthetic fact"
    );
}

#[tokio::test]
async fn native_import_requires_parent_receipt_and_erases_derived_children() {
    let (mut f, mut plan, parent) = setup().await;
    let mut child = f.record.clone();
    child.id = format!("mem_{}", Uuid::new_v4());
    child.lineage_id =
        super::super::metrix::stable_id("lineage", &f.scope.upstream_owner_id, &child.id);
    child.lineage_parents = vec![f.record.lineage_id];
    let mut v = version(child.clone());
    v.sources[0].incarnation_id =
        super::super::metrix::stable_id("source", &f.scope.upstream_owner_id, &v.sources[0].id);
    let raw =
        serde_json::to_string(&serde_json::json!({"lineage_id":child.lineage_id,"items":[v]}))
            .unwrap();
    plan.groups.push(GroupReceipt {
        lineage_id: child.lineage_id,
        sha256: hex::encode(Sha256::digest(raw.as_bytes())),
        versions: 1,
    });
    f.store
        .begin_metrix_import(&f.scope, &f.fence, &plan)
        .await
        .unwrap();
    assert_eq!(
        f.store
            .import_metrix_group(&f.scope, &f.fence, &plan, &raw)
            .await
            .unwrap_err(),
        Error::Incomplete
    );
    f.store
        .import_metrix_group(&f.scope, &f.fence, &plan, &parent)
        .await
        .unwrap();
    f.store
        .import_metrix_group(&f.scope, &f.fence, &plan, &raw)
        .await
        .unwrap();
    f.store
        .finish_metrix_import(&f.scope, &f.fence, &plan)
        .await
        .unwrap();
    let selector = family::Selector::Item {
        id: f.record.id.clone(),
    };
    let preview = f
        .store
        .preview_erasure(&f.scope, &f.fence, selector.clone())
        .await
        .unwrap();
    let job = Uuid::new_v4();
    let receipt = f
        .store
        .fence(
            &f.scope,
            &f.fence,
            selector,
            Confirmation {
                preview_id: preview.id,
                digest: preview.digest,
            },
            job,
            1,
        )
        .await
        .unwrap();
    assert_eq!(receipt.lineages, 2);
    f.fence.deletion_watermark = 1;
    f.store
        .erase_batch(&f.scope, &f.fence, job, 200)
        .await
        .unwrap();
    assert_eq!(
        f.store
            .import_metrix_group(&f.scope, &f.fence, &plan, &raw)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    assert_eq!(
        f.store
            .detail(&f.scope, &f.fence, &child.id)
            .await
            .unwrap_err(),
        Error::NotFound
    );
}

#[tokio::test]
async fn native_operational_history_preserves_rows_without_resolver_authority() {
    let (f, mut plan, raw) = setup().await;
    let mut value: Value = serde_json::from_str(&raw).unwrap();
    value["items"][0]["record"]["kind"] = serde_json::json!("pointer");
    let definition = serde_json::json!({"resolver_kind":"host","resolver_target_id":"old-host",
        "paths_json":["docs/plan.md"],"object_refs_json":[]});
    let mut pointer = definition.clone();
    pointer["id"] = serde_json::json!("pointer");
    pointer["owner_id"] = serde_json::json!(f.scope.upstream_owner_id);
    pointer["scope_type"] = serde_json::json!(f.scope.scope_type);
    pointer["scope_id"] = serde_json::json!(f.scope.upstream_project_id);
    pointer["memory_item_id"] = serde_json::json!(f.record.id);
    pointer["current_revision_id"] = serde_json::json!("revision");
    let mut revision = definition;
    revision["id"] = serde_json::json!("revision");
    revision["owner_id"] = serde_json::json!(f.scope.upstream_owner_id);
    revision["pointer_id"] = serde_json::json!("pointer");
    let history = serde_json::json!({"kind":"pointer","execution_authorized":false,
        "source":{"original":pointer,"sha256":"b".repeat(64)},
        "history":[{"relation":"memory_pointer_revisions","original":revision,"sha256":"c".repeat(64)}]});
    value["items"][0]["record"]["metrix_operational"] = history.clone();
    let raw = serde_json::to_string(&value).unwrap();
    plan.groups[0].sha256 = hex::encode(Sha256::digest(raw.as_bytes()));
    f.store
        .begin_metrix_import(&f.scope, &f.fence, &plan)
        .await
        .unwrap();
    f.store
        .import_metrix_group(&f.scope, &f.fence, &plan, &raw)
        .await
        .unwrap();
    f.store
        .finish_metrix_import(&f.scope, &f.fence, &plan)
        .await
        .unwrap();
    f.store
        .import_metrix_group(&f.scope, &f.fence, &plan, &raw)
        .await
        .unwrap();
    let stored = f
        .store
        .detail(&f.scope, &f.fence, &f.record.id)
        .await
        .unwrap();
    assert_eq!(stored.record.extensions["metrix_operational"], history);
    let count:i64=sqlx::query_scalar("SELECT (SELECT count(*) FROM memory_operational_hosts WHERE binding_id=$1)+(SELECT count(*) FROM memory_pointer_commands WHERE binding_id=$1)")
        .bind(f.scope.binding_id).fetch_one(&f.store.pool).await.unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn native_episode_history_replays_exactly_without_creating_capture_or_jobs() {
    let (f, mut plan, raw) = setup().await;
    let mut group: Value = serde_json::from_str(&raw).unwrap();
    let original = serde_json::json!({"id":"memevent_fixture", "memory_item_id":f.record.id,
        "owner_id":f.scope.upstream_owner_id,"scope_type":f.scope.scope_type,"scope_id":f.scope.upstream_project_id,
        "commands_run_json":["Synthetic historical command"],"consolidation_requested":true});
    let history = serde_json::json!([{"sha256":hex::encode(Sha256::digest(serde_json::to_vec(&original).unwrap())),
        "original":original,"processing_authorized":false}]);
    group["items"][0]["record"]["kind"] = serde_json::json!("episodic");
    group["items"][0]["record"]["metrix_episodic"] = history.clone();
    let raw = serde_json::to_string(&group).unwrap();
    plan.groups[0].sha256 = hex::encode(Sha256::digest(raw.as_bytes()));
    f.store
        .begin_metrix_import(&f.scope, &f.fence, &plan)
        .await
        .unwrap();
    for _ in 0..2 {
        f.store
            .import_metrix_group(&f.scope, &f.fence, &plan, &raw)
            .await
            .unwrap();
    }
    f.store
        .finish_metrix_import(&f.scope, &f.fence, &plan)
        .await
        .unwrap();
    let saved: Value = sqlx::query_scalar(
        "SELECT payload->'metrix_episodic' FROM memory_item_versions WHERE binding_id=$1 AND id=$2",
    )
    .bind(f.scope.binding_id)
    .bind(&f.record.id)
    .fetch_one(&f.store.pool)
    .await
    .unwrap();
    assert_eq!(saved, history);
    let activated: i64 = sqlx::query_scalar("SELECT (SELECT count(*) FROM memory_capture_sources WHERE binding_id=$1)+(SELECT count(*) FROM memory_jobs WHERE binding_id=$1)")
        .bind(f.scope.binding_id).fetch_one(&f.store.pool).await.unwrap();
    assert_eq!(activated, 0);
}

#[tokio::test]
async fn serving_import_fills_a_prepared_real_binding_without_serving_it() {
    let mut f = empty_fixture().await;
    let pool = f.store.pool.clone();
    // An independently provisioned real binding; fixture processes never see it.
    sqlx::query("UPDATE memory_item_store_state SET fixture_only=false WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        crate::memory::service::serving::prepare_import(&pool, f.scope.binding_id)
            .await
            .unwrap(),
        "off"
    );
    let epochs: Vec<i64> =
        sqlx::query_scalar("SELECT policy_epochs FROM memory_item_store_state WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    f.fence.mode = Mode::Off;
    f.fence.paused = true;
    f.fence.policy_epochs = epochs;
    f.record.policy_epochs = f.fence.policy_epochs.clone();
    f.record.id = format!("mem_{}", Uuid::new_v4());
    f.record.provenance_completeness = Completeness::Verified;
    f.record.lineage_id =
        super::super::metrix::stable_id("lineage", &f.scope.upstream_owner_id, &f.record.id);
    f.record.extensions.insert(
        "metrix_source_sha256".into(),
        Value::String(hex::encode(Sha256::digest(b"synthetic source row"))),
    );
    let mut v = version(f.record.clone());
    v.sources[0].incarnation_id =
        super::super::metrix::stable_id("source", &f.scope.upstream_owner_id, &v.sources[0].id);
    let raw =
        serde_json::to_string(&serde_json::json!({"lineage_id":f.record.lineage_id,"items":[v]}))
            .unwrap();
    let plan = Manifest {
        contract_version: VERSION.into(),
        source_head: SOURCE_HEAD.into(),
        source_manifest_sha256: "b".repeat(64),
        snapshot_id: Uuid::new_v4(),
        production_ready: false,
        deletions: vec![],
        mapping: Mapping {
            source_owner: f.scope.upstream_owner_id.clone(),
            source_scope_type: f.scope.scope_type.clone(),
            source_scope_id: f.scope.upstream_project_id.clone(),
            target_tenant: f.scope.tenant_id,
            target_binding: f.scope.binding_id,
            target_repository: f.scope.repository_id,
            policy_epochs: f.fence.policy_epochs.clone(),
        },
        groups: vec![GroupReceipt {
            lineage_id: f.record.lineage_id,
            sha256: hex::encode(Sha256::digest(raw.as_bytes())),
            versions: 1,
        }],
    };
    // A fixture process refuses the real binding.
    assert!(
        ItemStore::new(pool.clone(), AuthoritySelection::OwnedFixture)
            .begin_metrix_import(&f.scope, &f.fence, &plan)
            .await
            .is_err()
    );
    let serving = ItemStore::new(pool.clone(), AuthoritySelection::Serving);
    serving
        .begin_metrix_import(&f.scope, &f.fence, &plan)
        .await
        .unwrap();
    serving
        .import_metrix_group(&f.scope, &f.fence, &plan, &raw)
        .await
        .unwrap();
    serving
        .finish_metrix_import(&f.scope, &f.fence, &plan)
        .await
        .unwrap();
    let state:(String,bool,bool,i64)=sqlx::query_as("SELECT mode,paused,fixture_only,(SELECT count(*) FROM memory_item_versions WHERE binding_id=$1) FROM memory_item_store_state WHERE binding_id=$1")
        .bind(f.scope.binding_id).fetch_one(&pool).await.unwrap();
    assert_eq!(state, ("off".into(), true, false, 1));
    // Serving starts only with the explicit operator command.
    assert_eq!(
        crate::memory::service::serving::enable(&pool, f.scope.binding_id, false)
            .await
            .unwrap(),
        "learn"
    );
}

#[test]
fn only_marked_scope_matching_unverified_history_is_served_by_scope() {
    let mut r = crate::memory::domain::tests::record();
    r.provenance_completeness = Completeness::Unknown;
    r.scope_type = "project".into();
    r.applicability = Applicability::Project {
        repository_id: Uuid::new_v4(),
    };
    assert!(!super::super::metrix::scope_served(&r));
    r.extensions
        .insert("metrix_scope_applicability".into(), Value::Bool(true));
    assert!(super::super::metrix::scope_served(&r));
    r.applicability = Applicability::OwnerPreference;
    assert!(!super::super::metrix::scope_served(&r));
    r.scope_type = "global_user".into();
    assert!(super::super::metrix::scope_served(&r));
    r.applicability = Applicability::Quarantine;
    assert!(!super::super::metrix::scope_served(&r));
}
