use super::*;
#[tokio::test]
async fn immutable_successors_atomic_receipts_and_half_open_history() {
    let f = fixture().await;
    let e = edit(&f.record);
    let receipt = perform(&f, "edit-1", e.clone()).await.unwrap();
    assert_eq!(
        perform(&f, "edit-1", e.clone()).await.unwrap().item_id,
        receipt.item_id
    );
    let mut changed = e;
    changed.replacement.title = "Different payload".into();
    assert_eq!(
        perform(&f, "edit-1", changed).await.unwrap_err(),
        Error::Conflict
    );
    let before = f
        .store
        .detail(&f.scope, &f.fence, &f.record.id)
        .await
        .unwrap();
    assert_eq!(before.record, f.record);
    assert_eq!(
        before.successor_id.as_deref(),
        Some(receipt.item_id.as_str())
    );
    let after = f
        .store
        .detail(&f.scope, &f.fence, &receipt.item_id)
        .await
        .unwrap();
    assert_eq!(after.record.content, "Owner corrected synthetic fact");
    assert!(after.record.requires_owner());
    assert_eq!(
        before.recorded_until,
        Some(after.record.recorded_from.clone())
    );
    assert_eq!(after.sources.len(), 2);
    for (time, id) in [
        (f.record.recorded_from.clone(), f.record.id.clone()),
        (after.record.recorded_from.clone(), after.record.id.clone()),
    ] {
        let page = f
            .store
            .library(
                &f.scope,
                &f.fence,
                LibraryQuery {
                    as_of: Some(time),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].record.id, id);
    }
    assert_eq!(
        f.store
            .history(&f.scope, &f.fence, &receipt.item_id, Default::default())
            .await
            .unwrap()
            .items
            .len(),
        2
    );
    assert!(sqlx::query("UPDATE memory_item_versions SET payload=jsonb_set(payload,'{content}','\"tampered\"') WHERE tenant_id=$1").bind(f.scope.tenant_id).execute(&f.store.pool).await.is_err());
    assert!(
        sqlx::query("DELETE FROM memory_item_sources WHERE tenant_id=$1")
            .bind(f.scope.tenant_id)
            .execute(&f.store.pool)
            .await
            .is_err()
    );
}
#[tokio::test]
async fn competing_edits_commit_exactly_one_successor() {
    let f = fixture().await;
    let (a, b) = tokio::join!(
        perform(&f, "a", edit(&f.record)),
        perform(&f, "b", edit(&f.record))
    );
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    assert_eq!(
        f.store
            .enumerate(&f.scope, &f.fence)
            .await
            .unwrap()
            .versions,
        2
    );
}
#[tokio::test]
async fn key_collision_rolls_back_predecessor_and_receipt() {
    let f = fixture().await;
    let mut other = f.record.clone();
    other.id = "other-key".into();
    other.lineage_id = Uuid::new_v4();
    other.entity_id = Some("entity".into());
    other.attribute_key = Some("feature".into());
    import(&f, vec![version(other.clone())]).await.unwrap();
    let mut e = edit(&f.record);
    e.replacement.entity_id = other.entity_id;
    e.replacement.attribute_key = other.attribute_key;
    assert_eq!(
        perform(&f, "collision", e).await.unwrap_err(),
        Error::Conflict
    );
    assert!(f
        .store
        .detail(&f.scope, &f.fence, &f.record.id)
        .await
        .unwrap()
        .recorded_until
        .is_none());
    let n: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_item_receipts WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.store.pool)
            .await
            .unwrap();
    assert_eq!(n, 0);
}
#[tokio::test]
async fn fixture_roundtrip_preserves_ids_deleted_revoked_and_unknown_fields() {
    let f = fixture().await;
    let mut deleted = f.record.clone();
    deleted.id = "deleted-fixture".into();
    deleted.lineage_id = Uuid::new_v4();
    deleted.status = "deleted".into();
    deleted.deleted_at = Some("2026-02-01T00:00:00Z".into());
    let v = version(deleted.clone());
    import(&f, vec![v.clone()]).await.unwrap();
    let inventory = f.store.enumerate(&f.scope, &f.fence).await.unwrap();
    let page = f
        .store
        .export_page(&f.scope, &f.fence, inventory.snapshot_revision, None, 200)
        .await
        .unwrap();
    let exported = page
        .items
        .iter()
        .find(|v| v.record.id == deleted.id)
        .unwrap();
    assert_eq!(exported, &v);
    assert_eq!(exported.sources[0].metadata["revoked"], true);
    assert_eq!(exported.record.extensions["usefulness_score"], 0.7);
    assert_eq!(import(&f, page.items).await.unwrap_err(), Error::Conflict);
    let alias = f
        .store
        .resolve_alias(&f.scope, &f.fence, &f.record.aliases[0])
        .await;
    assert_eq!(alias.unwrap().record.id, f.record.id); // deleted aliases cannot shadow live records
    let mut ambiguous = f.record.clone();
    ambiguous.id = "ambiguous-alias".into();
    ambiguous.lineage_id = Uuid::new_v4();
    import(&f, vec![version(ambiguous)]).await.unwrap();
    assert_eq!(
        f.store
            .resolve_alias(&f.scope, &f.fence, &f.record.aliases[0])
            .await
            .unwrap_err(),
        Error::NotFound
    );
}
#[tokio::test]
async fn cursors_bind_actor_filter_snapshot_and_expiry() {
    let f = fixture().await;
    let mut r = f.record.clone();
    r.id = "z-second".into();
    r.lineage_id = Uuid::new_v4();
    import(&f, vec![version(r)]).await.unwrap();
    let query = LibraryQuery {
        limit: Some(1),
        ..Default::default()
    };
    let page = f
        .store
        .library(&f.scope, &f.fence, query.clone())
        .await
        .unwrap();
    let mut next = query.clone();
    next.cursor = page.next_cursor.clone();
    let second = f
        .store
        .library(&f.scope, &f.fence, next.clone())
        .await
        .unwrap();
    assert_ne!(second.items[0].record.id, page.items[0].record.id);
    next.status = Some("archived".into());
    assert_eq!(
        f.store.library(&f.scope, &f.fence, next).await.unwrap_err(),
        Error::Expired
    );
    perform(&f, "change", edit(&f.record)).await.unwrap();
    let mut stale = query;
    stale.cursor = page.next_cursor;
    assert_eq!(
        f.store
            .library(&f.scope, &f.fence, stale)
            .await
            .unwrap_err(),
        Error::Expired
    );
}

#[tokio::test]
async fn deleted_lineage_cannot_be_hydrated_through_historical_reads() {
    let f = fixture().await;
    let mut e = edit(&f.record);
    e.replacement.status = "deleted".into();
    e.replacement.deleted_at = Some("2026-09-27T00:00:00Z".into());
    let receipt = perform(&f, "delete", e.clone()).await.unwrap();
    assert_eq!(
        perform(&f, "delete", e).await.unwrap().item_id,
        receipt.item_id
    );
    assert_eq!(
        f.store
            .detail(&f.scope, &f.fence, &f.record.id)
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert!(f
        .store
        .library(
            &f.scope,
            &f.fence,
            LibraryQuery {
                as_of: Some(f.record.recorded_from.clone()),
                ..Default::default()
            }
        )
        .await
        .unwrap()
        .items
        .is_empty());
    let inventory = f.store.enumerate(&f.scope, &f.fence).await.unwrap();
    let page = f
        .store
        .export_page(&f.scope, &f.fence, inventory.snapshot_revision, None, 200)
        .await
        .unwrap();
    assert_eq!(page.items.len(), 2);
}

#[tokio::test]
async fn closed_fixture_history_roundtrips_to_separate_tenant_without_data_loss() {
    let f = fixture().await;
    let done = perform(&f, "version", edit(&f.record)).await.unwrap();
    let inventory = f.store.enumerate(&f.scope, &f.fence).await.unwrap();
    let exported = f
        .store
        .export_page(&f.scope, &f.fence, inventory.snapshot_revision, None, 200)
        .await
        .unwrap();
    let mut target = empty_fixture().await;
    target.scope.repository_id = f.scope.repository_id;
    sqlx::query("UPDATE memory_facade_bindings SET repository_id=$2 WHERE id=$1")
        .bind(target.scope.binding_id)
        .bind(target.scope.repository_id)
        .execute(&target.store.pool)
        .await
        .unwrap();
    let expected = serde_json::to_value(&exported.items).unwrap();
    target
        .store
        .import_fixture(&target.scope, &target.fence, exported)
        .await
        .unwrap();
    let inventory = target
        .store
        .enumerate(&target.scope, &target.fence)
        .await
        .unwrap();
    let restored = target
        .store
        .export_page(
            &target.scope,
            &target.fence,
            inventory.snapshot_revision,
            None,
            200,
        )
        .await
        .unwrap();
    assert_eq!(serde_json::to_value(&restored.items).unwrap(), expected);
    assert_eq!(
        target
            .store
            .resolve_alias(&target.scope, &target.fence, &f.record.aliases[0])
            .await
            .unwrap()
            .record
            .id,
        done.item_id
    );
}
