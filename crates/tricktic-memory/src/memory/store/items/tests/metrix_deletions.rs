use super::*;
use crate::memory::store::items::metrix::{stable_id, Deletion, Group};
use sha2::{Digest, Sha256};

fn deletion(id: &str) -> Deletion {
    Deletion {
        object_type: "memory_item".into(),
        object_id: id.into(),
        audit_id: format!("audit-{id}"),
        deleted_at: "2026-10-05T00:00:00Z".into(),
    }
}

#[tokio::test]
async fn source_hard_deletion_precedes_content_and_replays_without_resurrection() {
    let (f, mut plan, raw) = super::metrix::setup().await;
    plan.deletions = vec![deletion(&f.record.id)];
    f.store
        .begin_metrix_import(&f.scope, &f.fence, &plan)
        .await
        .unwrap();
    f.store
        .begin_metrix_import(&f.scope, &f.fence, &plan)
        .await
        .unwrap();
    assert_eq!(
        f.store
            .import_metrix_group(&f.scope, &f.fence, &plan, &raw)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_metrix_tombstones WHERE source_owner=$1 AND object_id=$2",
    )
    .bind(&f.scope.upstream_owner_id)
    .bind(&f.record.id)
    .fetch_one(&f.store.pool)
    .await
    .unwrap();
    assert_eq!(count, 1);
    let mut changed = plan.clone();
    changed.deletions[0].object_id = "another-object".into();
    assert_eq!(
        f.store
            .begin_metrix_import(&f.scope, &f.fence, &changed)
            .await
            .unwrap_err(),
        Error::Conflict
    );
}

#[tokio::test]
async fn old_snapshot_and_other_import_path_cannot_bypass_owner_wide_deletion() {
    let (f, mut plan, _) = super::metrix::setup().await;
    plan.deletions = vec![deletion(&f.record.id)];
    f.store
        .begin_metrix_import(&f.scope, &f.fence, &plan)
        .await
        .unwrap();
    let (other, mut stale, raw) = super::metrix::setup().await;
    let mut group: Group = serde_json::from_str(&raw).unwrap();
    group.items[0].record.id = f.record.id.clone();
    group.lineage_id = stable_id("lineage", &other.scope.upstream_owner_id, &f.record.id);
    group.items[0].record.lineage_id = group.lineage_id;
    stale.groups[0].lineage_id = group.lineage_id;
    let raw = serde_json::to_string(
        &serde_json::json!({"lineage_id":group.lineage_id,"items":group.items}),
    )
    .unwrap();
    stale.groups[0].sha256 = hex::encode(Sha256::digest(raw.as_bytes()));
    f.store
        .begin_metrix_import(&other.scope, &other.fence, &stale)
        .await
        .unwrap();
    assert_eq!(
        other
            .store
            .import_metrix_group(&other.scope, &other.fence, &stale, &raw)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    // The database guard covers the older fixture importer too; a missing v2
    // receipt cannot revive the same source identity in a new account binding.
    let group: Group = serde_json::from_str(&raw).unwrap();
    assert!(super::import(&other, group.items).await.is_err());
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_item_versions WHERE binding_id=$1")
            .bind(other.scope.binding_id)
            .fetch_one(&other.store.pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn source_tombstones_are_immutable_and_require_existing_target_erasure() {
    let (f, mut plan, raw) = super::metrix::setup().await;
    f.store
        .begin_metrix_import(&f.scope, &f.fence, &plan)
        .await
        .unwrap();
    f.store
        .import_metrix_group(&f.scope, &f.fence, &plan, &raw)
        .await
        .unwrap();
    plan.deletions = vec![deletion(&f.record.id)];
    assert_eq!(
        f.store
            .begin_metrix_import(&f.scope, &f.fence, &plan)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    let id = format!("absent-{}", Uuid::new_v4());
    sqlx::query("INSERT INTO memory_metrix_tombstones(source_owner,audit_id,scope_type,scope_id,object_type,object_id,deleted_at) VALUES($1,$2,'project',$3,'memory_item',$4,now())")
        .bind(&f.scope.upstream_owner_id).bind(format!("audit-{id}")).bind(&f.scope.upstream_project_id).bind(&id)
        .execute(&f.store.pool).await.unwrap();
    assert!(
        sqlx::query("DELETE FROM memory_metrix_tombstones WHERE object_id=$1")
            .bind(id)
            .execute(&f.store.pool)
            .await
            .is_err()
    );
}
