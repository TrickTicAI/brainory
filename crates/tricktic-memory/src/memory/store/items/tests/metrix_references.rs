use super::*;
use crate::memory::store::items::metrix::{
    self as migration,
    references::{Manifest, Receipt, Row, VERSION},
};
use serde_json::json;
use sha2::{Digest, Sha256};

async fn setup() -> (Fixture, Manifest, Row) {
    let (mut f, mut items, raw) = super::metrix::setup().await;
    f.scope.scope_type = "global_user".into();
    f.scope.upstream_project_id = f.scope.upstream_owner_id.clone();
    f.scope.repository_id = None;
    f.scope.sensitivities.push("sensitive".into());
    f.scope.grant_revision=sqlx::query_scalar("UPDATE memory_facade_grants SET sensitivities=$2,revision=revision+1 WHERE binding_id=$1 RETURNING revision")
        .bind(f.scope.binding_id).bind(&f.scope.sensitivities).fetch_one(&f.store.pool).await.unwrap();
    sqlx::query("UPDATE memory_facade_bindings SET scope_type='global_user',upstream_project_id=$2,repository_id=NULL WHERE id=$1")
        .bind(f.scope.binding_id).bind(&f.scope.upstream_owner_id).execute(&f.store.pool).await.unwrap();
    items.mapping.source_scope_type = f.scope.scope_type.clone();
    items.mapping.source_scope_id = f.scope.upstream_owner_id.clone();
    items.mapping.target_repository = None;
    let mut group: Value = serde_json::from_str(&raw).unwrap();
    group["items"][0]["record"]["scope_type"] = json!("global_user");
    group["items"][0]["record"]["scope_id"] = json!(f.scope.upstream_owner_id);
    group["items"][0]["record"]["applicability"] = json!({"kind":"owner_preference"});
    let raw = serde_json::to_string(&group).unwrap();
    items.groups[0].sha256 = hex::encode(Sha256::digest(raw.as_bytes()));
    f.store
        .begin_metrix_import(&f.scope, &f.fence, &items)
        .await
        .unwrap();
    f.store
        .import_metrix_group(&f.scope, &f.fence, &items, &raw)
        .await
        .unwrap();
    f.store
        .finish_metrix_import(&f.scope, &f.fence, &items)
        .await
        .unwrap();
    let relation = "memory_reference_snapshots";
    let source_id = serde_json::to_string(&[relation, "refsnap_é"]).unwrap();
    let row = Row {
        native_id: migration::stable_id(
            "reference_history",
            &f.scope.upstream_owner_id,
            &source_id,
        ),
        source_id,
        sha256: "e".repeat(64),
        relation: relation.into(),
        serving_authorized: false,
        repository: "org/repo".into(),
        original: json!({"id":"refsnap_é","owner_id":f.scope.upstream_owner_id,
            "repository":"org/repo","derived_from_commit":"a".repeat(40),"status":"partial",
            "sections_json":[{"kind":"repository","status":"partial"}]}),
    };
    let p = Manifest {
        contract_version: VERSION.into(),
        source_head: items.source_head,
        source_manifest_sha256: items.source_manifest_sha256,
        snapshot_id: items.snapshot_id,
        mapping: items.mapping,
        production_ready: false,
        rows: vec![Receipt {
            native_id: row.native_id,
            source_id: row.source_id.clone(),
            sha256: hex::encode(Sha256::digest(serde_json::to_vec(&row).unwrap())),
        }],
    };
    (f, p, row)
}
async fn import(f: &Fixture, p: &Manifest, row: &Row) {
    f.store
        .begin_metrix_reference_history(&f.scope, &f.fence, p)
        .await
        .unwrap();
    f.store
        .import_metrix_reference_history_row(
            &f.scope,
            &f.fence,
            p,
            &serde_json::to_string(row).unwrap(),
        )
        .await
        .unwrap();
    f.store
        .finish_metrix_reference_history(&f.scope, &f.fence, p)
        .await
        .unwrap();
}
#[tokio::test]
async fn reference_history_preserves_reports_with_scoped_export_and_replay() {
    let (mut f, p, row) = setup().await;
    import(&f, &p, &row).await;
    let snapshot = f
        .store
        .enumerate(&f.scope, &f.fence)
        .await
        .unwrap()
        .snapshot_revision;
    import(&f, &p, &row).await;
    assert_eq!(
        snapshot,
        f.store
            .enumerate(&f.scope, &f.fence)
            .await
            .unwrap()
            .snapshot_revision
    );
    let e = crate::memory::reference::References::from_store(f.store.clone());
    f.scope.sensitivities.retain(|v| v != "sensitive");
    f.scope.grant_revision=sqlx::query_scalar("UPDATE memory_facade_grants SET sensitivities=$2,revision=revision+1 WHERE binding_id=$1 RETURNING revision")
        .bind(f.scope.binding_id).bind(&f.scope.sensitivities).fetch_one(&f.store.pool).await.unwrap();
    assert!(e
        .export_metrix_reference_history(&f.scope, &f.fence, snapshot, None)
        .await
        .is_err());
    f.scope.sensitivities.push("sensitive".into());
    f.scope.grant_revision=sqlx::query_scalar("UPDATE memory_facade_grants SET sensitivities=$2,revision=revision+1 WHERE binding_id=$1 RETURNING revision")
        .bind(f.scope.binding_id).bind(&f.scope.sensitivities).fetch_one(&f.store.pool).await.unwrap();
    let exported = e
        .export_metrix_reference_history(&f.scope, &f.fence, snapshot, None)
        .await
        .unwrap();
    assert_eq!(exported["rows"][0]["original"], row.original);
    assert_eq!(exported["serving_authorized"], false);
    assert!(e
        .export_metrix_reference_history(&f.scope, &f.fence, snapshot + 1, None)
        .await
        .is_err());
}
#[tokio::test]
async fn reference_history_denies_forged_owner_or_learning_even_with_rehashed_receipts() {
    for fault in ["owner", "learning", "relation", "repository"] {
        let (f, mut p, mut row) = setup().await;
        match fault {
            "owner" => row.original["owner_id"] = json!("other"),
            "learning" => row.serving_authorized = true,
            "repository" => row.repository = "other/repo".into(),
            _ => row.relation = "unknown".into(),
        }
        let raw = serde_json::to_string(&row).unwrap();
        p.rows[0].sha256 = hex::encode(Sha256::digest(raw.as_bytes()));
        f.store
            .begin_metrix_reference_history(&f.scope, &f.fence, &p)
            .await
            .unwrap();
        assert!(f
            .store
            .import_metrix_reference_history_row(&f.scope, &f.fence, &p, &raw)
            .await
            .is_err());
    }
}
#[tokio::test]
async fn reference_history_erasure_scrubs_unknown_dependencies_and_refuses_replay() {
    let (mut f, p, row) = setup().await;
    import(&f, &p, &row).await;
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
    let remaining:i64=sqlx::query_scalar("SELECT count(*) FROM memory_metrix_reference_history WHERE binding_id=$1 AND (payload IS NOT NULL OR sha256 IS NOT NULL OR projection_sha256 IS NOT NULL)")
        .bind(f.scope.binding_id).fetch_one(&f.store.pool).await.unwrap();
    assert_eq!(remaining, 0);
    assert!(f
        .store
        .begin_metrix_reference_history(&f.scope, &f.fence, &p)
        .await
        .is_err());
    assert!(sqlx::query("UPDATE memory_metrix_reference_history SET payload=$2,sha256=repeat('e',64),projection_sha256=repeat('e',64) WHERE binding_id=$1")
        .bind(f.scope.binding_id).bind(json!(row)).execute(&f.store.pool).await.is_err());
    let e = crate::memory::reference::References::from_store(f.store.clone());
    e.apply_restore_ledger(&f.scope, &f.fence, 1).await.unwrap();
}

#[tokio::test]
async fn reference_history_project_deletion_fences_owner_report_snapshot() {
    let (f, p, row) = setup().await;
    import(&f, &p, &row).await;
    let old_snapshot = f
        .store
        .enumerate(&f.scope, &f.fence)
        .await
        .unwrap()
        .snapshot_revision;
    let mut scope = f.scope.clone();
    scope.binding_id = Uuid::new_v4();
    scope.scope_type = "project".into();
    scope.upstream_project_id = "project-erasure".into();
    scope.repository_id = Some(Uuid::new_v4());
    scope.grant_revision = 1;
    let grant = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,'project',$4)")
        .bind(scope.binding_id).bind(scope.tenant_id).bind(scope.repository_id).bind(&scope.upstream_project_id)
        .execute(&f.store.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$4,$5,$6,false,now()+interval '1 hour')")
        .bind(grant).bind(scope.binding_id).bind(scope.actor_id).bind(Uuid::new_v4()).bind(&scope.capabilities).bind(&scope.sensitivities)
        .execute(&f.store.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode,paused) VALUES($1,true,$2,1,true,'off',true)")
        .bind(scope.binding_id).bind(&f.fence.policy_epochs).execute(&f.store.pool).await.unwrap();
    let mut record = f.record.clone();
    record.id = format!("mem_{}", Uuid::new_v4());
    record.lineage_id = Uuid::new_v4();
    record.scope_type = scope.scope_type.clone();
    record.scope_id = scope.upstream_project_id.clone();
    record.applicability = Applicability::Project {
        repository_id: scope.repository_id.unwrap(),
    };
    let other = Fixture {
        store: f.store.clone(),
        scope,
        fence: f.fence.clone(),
        record,
        grant,
    };
    super::import(&other, vec![version(other.record.clone())])
        .await
        .unwrap();
    let selector = family::Selector::Item {
        id: other.record.id.clone(),
    };
    let preview = other
        .store
        .preview_erasure(&other.scope, &other.fence, selector.clone())
        .await
        .unwrap();
    other
        .store
        .fence(
            &other.scope,
            &other.fence,
            selector,
            Confirmation {
                preview_id: preview.id,
                digest: preview.digest,
            },
            Uuid::new_v4(),
            1,
        )
        .await
        .unwrap();
    let new_snapshot = f
        .store
        .enumerate(&f.scope, &f.fence)
        .await
        .unwrap()
        .snapshot_revision;
    assert!(new_snapshot > old_snapshot);
    let evidence = crate::memory::reference::References::from_store(f.store.clone());
    assert!(evidence
        .export_metrix_reference_history(&f.scope, &f.fence, old_snapshot, None)
        .await
        .is_err());
    assert_eq!(
        evidence
            .export_metrix_reference_history(&f.scope, &f.fence, new_snapshot, None)
            .await
            .unwrap()["rows"],
        json!([])
    );
}

#[tokio::test]
async fn reference_child_requires_exact_imported_parent_and_repository() {
    let (f, mut p, parent) = setup().await;
    let source_id =
        serde_json::to_string(&["memory_reference_rows", "refsnap_é", "refrow_😀"]).unwrap();
    let mut child = Row {
        native_id: migration::stable_id(
            "reference_history",
            &f.scope.upstream_owner_id,
            &source_id,
        ),
        source_id,
        sha256: "f".repeat(64),
        relation: "memory_reference_rows".into(),
        repository: "org/repo".into(),
        serving_authorized: false,
        original: json!({"snapshot_id":"refsnap_é","id":"refrow_😀","owner_id":f.scope.upstream_owner_id,
            "summary":"Original reference","embedding_model":"old-space","embedding_dimensions":256}),
    };
    let raw = serde_json::to_string(&child).unwrap();
    p.rows.push(Receipt {
        native_id: child.native_id,
        source_id: child.source_id.clone(),
        sha256: hex::encode(Sha256::digest(raw.as_bytes())),
    });
    f.store
        .begin_metrix_reference_history(&f.scope, &f.fence, &p)
        .await
        .unwrap();
    assert!(f
        .store
        .import_metrix_reference_history_row(&f.scope, &f.fence, &p, &raw)
        .await
        .is_err());
    f.store
        .import_metrix_reference_history_row(
            &f.scope,
            &f.fence,
            &p,
            &serde_json::to_string(&parent).unwrap(),
        )
        .await
        .unwrap();
    assert!(f
        .store
        .finish_metrix_reference_history(&f.scope, &f.fence, &p)
        .await
        .is_err());
    f.store
        .import_metrix_reference_history_row(&f.scope, &f.fence, &p, &raw)
        .await
        .unwrap();
    f.store
        .finish_metrix_reference_history(&f.scope, &f.fence, &p)
        .await
        .unwrap();
    f.store
        .import_metrix_reference_history_row(&f.scope, &f.fence, &p, &raw)
        .await
        .unwrap();
    let sources: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_reference_sources WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.store.pool)
            .await
            .unwrap();
    assert_eq!(sources, 0);
    // A rehashed wire payload cannot invent a new parent/repository mapping.
    child.repository = "wrong/repo".into();
    let raw = serde_json::to_string(&child).unwrap();
    p.rows[1].sha256 = hex::encode(Sha256::digest(raw.as_bytes()));
    assert!(f
        .store
        .begin_metrix_reference_history(&f.scope, &f.fence, &p)
        .await
        .is_err());
}
