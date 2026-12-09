use super::*;
use family::Selector;
#[tokio::test]
async fn erasure_fences_all_history_before_bounded_replayable_cleanup() {
    let mut f = fixture().await;
    let receipt = perform(&f, "edit", edit(&f.record)).await.unwrap();
    let selector = Selector::Item {
        id: f.record.id.clone(),
    };
    let p = f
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
                preview_id: p.id,
                digest: p.digest,
            },
            job,
            1,
        )
        .await
        .unwrap();
    assert_eq!(
        f.store
            .detail(&f.scope, &f.fence, &receipt.item_id)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    f.fence.deletion_watermark = 1;
    for id in [&f.record.id, &receipt.item_id] {
        assert_eq!(
            f.store.detail(&f.scope, &f.fence, id).await.unwrap_err(),
            Error::NotFound
        )
    }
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
    assert!(
        !f.store
            .erase_batch(&f.scope, &f.fence, job, 1)
            .await
            .unwrap()
            .active_complete
    );
    assert!(
        f.store
            .erase_batch(&f.scope, &f.fence, job, 1)
            .await
            .unwrap()
            .active_complete
    );
    assert!(
        f.store
            .erase_batch(&f.scope, &f.fence, job, 1)
            .await
            .unwrap()
            .active_complete
    );
    let left: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_item_sources WHERE tenant_id=$1 AND payload IS NOT NULL",
    )
    .bind(f.scope.tenant_id)
    .fetch_one(&f.store.pool)
    .await
    .unwrap();
    assert_eq!(left, 0);
    assert!(f
        .store
        .apply_restore_ledger(&f.scope, &f.fence, Some(1))
        .await
        .is_ok());
    assert_eq!(
        f.store
            .apply_restore_ledger(&f.scope, &f.fence, None)
            .await
            .unwrap_err(),
        Error::Incomplete
    );
    assert_eq!(
        f.store
            .apply_restore_ledger(&f.scope, &f.fence, Some(2))
            .await
            .unwrap_err(),
        Error::Incomplete
    );
    f.store
        .apply_restore_ledger(&f.scope, &f.fence, Some(1))
        .await
        .unwrap();
    let inventory = f.store.enumerate(&f.scope, &f.fence).await.unwrap();
    let page = f
        .store
        .export_page(&f.scope, &f.fence, inventory.snapshot_revision, None, 200)
        .await
        .unwrap();
    assert!(page.items.is_empty());
    assert_eq!(page.erased.len(), 2);
    assert!(!serde_json::to_string(&page).unwrap().contains("Synthetic"));
    assert_eq!(
        import(&f, vec![version(f.record.clone())])
            .await
            .unwrap_err(),
        Error::NotFound
    );
    let mut resurrected = f.record.clone();
    resurrected.id = "new-id".into();
    resurrected.lineage_id = Uuid::new_v4();
    resurrected.lineage_parents = vec![f.record.lineage_id];
    assert_eq!(
        import(&f, vec![version(resurrected)]).await.unwrap_err(),
        Error::NotFound
    );
}
#[tokio::test]
async fn source_erasure_covers_descendants_and_preserves_unrelated_shared_objects() {
    let mut f = fixture().await;
    let original = f
        .store
        .detail(&f.scope, &f.fence, &f.record.id)
        .await
        .unwrap();
    let mut derived = f.record.clone();
    derived.id = "derived".into();
    derived.lineage_id = Uuid::new_v4();
    derived.lineage_parents = vec![f.record.lineage_id];
    import(&f, vec![version(derived.clone())]).await.unwrap();
    let mut unrelated = f.record.clone();
    unrelated.id = "unrelated".into();
    unrelated.lineage_id = Uuid::new_v4();
    let unrelated_v = Version {
        record: unrelated.clone(),
        sources: original.sources.clone(),
        recorded_until: None,
        successor_id: None,
    };
    import(&f, vec![unrelated_v]).await.unwrap();
    let selector = Selector::Item {
        id: f.record.id.clone(),
    };
    let p = f
        .store
        .preview_erasure(&f.scope, &f.fence, selector.clone())
        .await
        .unwrap();
    let job = Uuid::new_v4();
    let r = f
        .store
        .fence(
            &f.scope,
            &f.fence,
            selector,
            Confirmation {
                preview_id: p.id,
                digest: p.digest,
            },
            job,
            1,
        )
        .await
        .unwrap();
    assert_eq!(r.lineages, 2);
    f.fence.deletion_watermark = 1;
    f.store
        .erase_batch(&f.scope, &f.fence, job, 200)
        .await
        .unwrap();
    assert!(f
        .store
        .detail(&f.scope, &f.fence, &unrelated.id)
        .await
        .is_ok());
    assert!(f
        .store
        .detail(&f.scope, &f.fence, &derived.id)
        .await
        .is_err());
    let selector = Selector::Source {
        incarnation_id: original.sources[0].incarnation_id,
    };
    // A wider source erasure retains prior object fences and adds the source fence.
    let p = f
        .store
        .preview_erasure(&f.scope, &f.fence, selector.clone())
        .await
        .unwrap();
    let result = f
        .store
        .fence(
            &f.scope,
            &f.fence,
            selector,
            Confirmation {
                preview_id: p.id,
                digest: p.digest,
            },
            Uuid::new_v4(),
            2,
        )
        .await;
    let receipt = result.unwrap();
    f.fence.deletion_watermark = 2;
    f.store
        .erase_batch(&f.scope, &f.fence, receipt.job_id, 200)
        .await
        .unwrap();
    assert_eq!(
        f.store
            .detail(&f.scope, &f.fence, &unrelated.id)
            .await
            .unwrap_err(),
        Error::NotFound
    );
    let mut new_source = f.record.clone();
    new_source.id = "reimport-source".into();
    new_source.lineage_id = Uuid::new_v4();
    let mut v = version(new_source);
    v.sources = original.sources;
    assert_eq!(import(&f, vec![v]).await.unwrap_err(), Error::NotFound);
}
#[tokio::test]
async fn stale_preview_cannot_erase_newer_versions() {
    let f = fixture().await;
    let selector = Selector::Item {
        id: f.record.id.clone(),
    };
    let p = f
        .store
        .preview_erasure(&f.scope, &f.fence, selector.clone())
        .await
        .unwrap();
    perform(&f, "race", edit(&f.record)).await.unwrap();
    assert_eq!(
        f.store
            .fence(
                &f.scope,
                &f.fence,
                selector,
                Confirmation {
                    preview_id: p.id,
                    digest: p.digest
                },
                Uuid::new_v4(),
                1
            )
            .await
            .unwrap_err(),
        Error::Conflict
    );
    assert!(f
        .store
        .detail(&f.scope, &f.fence, &f.record.id)
        .await
        .is_ok());
}

#[tokio::test]
async fn fence_confirmation_replay_is_bound_to_same_job_actor_and_selector() {
    let mut f = fixture().await;
    let selector = Selector::Item {
        id: f.record.id.clone(),
    };
    let p = f
        .store
        .preview_erasure(&f.scope, &f.fence, selector.clone())
        .await
        .unwrap();
    let c = Confirmation {
        preview_id: p.id,
        digest: p.digest,
    };
    let job = Uuid::new_v4();
    f.store
        .fence(&f.scope, &f.fence, selector.clone(), c.clone(), job, 1)
        .await
        .unwrap();
    f.fence.deletion_watermark = 1;
    let replay = f
        .store
        .fence(&f.scope, &f.fence, selector.clone(), c.clone(), job, 1)
        .await
        .unwrap();
    assert!(!replay.active_complete);
    assert_eq!(
        f.store
            .fence(
                &f.scope,
                &f.fence,
                Selector::Item {
                    id: "different".into()
                },
                c.clone(),
                job,
                1
            )
            .await
            .unwrap_err(),
        Error::Conflict
    );
    f.store
        .erase_batch(&f.scope, &f.fence, job, 200)
        .await
        .unwrap();
    assert!(
        f.store
            .fence(&f.scope, &f.fence, selector, c, job, 1)
            .await
            .unwrap()
            .active_complete
    );
}

#[tokio::test]
async fn read_transaction_serializes_against_policy_and_erasure_fences() {
    let f = fixture().await;
    let a = f
        .store
        .access(&f.scope, &f.fence, "memory.inspect", false)
        .await
        .unwrap();
    let pool = f.store.pool.clone();
    let binding = f.scope.binding_id;
    let waiting = tokio::spawn(async move {
        sqlx::query(
            "UPDATE memory_item_store_state SET policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1",
        )
        .bind(binding)
        .execute(&pool)
        .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    assert!(!waiting.is_finished());
    a.tx.commit().await.unwrap();
    waiting.await.unwrap().unwrap();
    assert_eq!(
        f.store
            .detail(&f.scope, &f.fence, &f.record.id)
            .await
            .unwrap_err(),
        Error::Conflict
    );
}

#[tokio::test]
async fn tombstone_restore_requires_independent_ledger_and_preserves_opaque_source_ids() {
    let mut f = fixture().await;
    let selector = Selector::Item {
        id: f.record.id.clone(),
    };
    let p = f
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
                preview_id: p.id,
                digest: p.digest,
            },
            job,
            1,
        )
        .await
        .unwrap();
    f.fence.deletion_watermark = 1;
    let inventory = f.store.enumerate(&f.scope, &f.fence).await.unwrap();
    // Export is content-free even before cleanup has run.
    let page = f
        .store
        .export_page(&f.scope, &f.fence, inventory.snapshot_revision, None, 200)
        .await
        .unwrap();
    assert!(page.items.is_empty());
    assert_eq!(page.erased.len(), 1);
    let serialized = serde_json::to_vec(&page).unwrap();
    assert!(!String::from_utf8_lossy(&serialized).contains("Synthetic"));
    let mut target = empty_fixture().await;
    target.fence.deletion_watermark = 1;
    sqlx::query("UPDATE memory_item_store_state SET deletion_watermark=1 WHERE binding_id=$1")
        .bind(target.scope.binding_id)
        .execute(&target.store.pool)
        .await
        .unwrap();
    assert_eq!(
        target
            .store
            .import_fixture(&target.scope, &target.fence, page)
            .await
            .unwrap_err(),
        Error::Incomplete
    );
    sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id) VALUES($1,$2,$3,1,$4)").bind(target.scope.tenant_id).bind(target.scope.binding_id).bind(job).bind(f.record.lineage_id).execute(&target.store.pool).await.unwrap();
    target
        .store
        .import_fixture(
            &target.scope,
            &target.fence,
            serde_json::from_slice(&serialized).unwrap(),
        )
        .await
        .unwrap();
    let inventory = target
        .store
        .enumerate(&target.scope, &target.fence)
        .await
        .unwrap();
    assert_eq!(inventory.erased_versions, 1);
    assert_eq!(inventory.sources, 1);
    assert!(target
        .store
        .verify_absent(&target.scope, &target.fence, job)
        .await
        .unwrap());
}
