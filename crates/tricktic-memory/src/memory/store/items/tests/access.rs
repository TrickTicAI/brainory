use super::*;
#[tokio::test]
async fn explicit_selection_scope_grants_and_revocation_fail_closed() {
    let f = fixture().await;
    let default = ItemStore::new(f.store.pool.clone(), Default::default());
    assert_eq!(
        default
            .detail(&f.scope, &f.fence, &f.record.id)
            .await
            .unwrap_err(),
        Error::Unavailable
    );
    let mut forged = f.scope.clone();
    forged.tenant_id = Uuid::new_v4();
    assert_eq!(
        f.store
            .detail(&forged, &f.fence, &f.record.id)
            .await
            .unwrap_err(),
        Error::NotFound
    );
    forged = f.scope.clone();
    forged.sensitivities.push("sensitive".into());
    assert_eq!(
        f.store
            .detail(&forged, &f.fence, &f.record.id)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(f.grant)
        .execute(&f.store.pool)
        .await
        .unwrap();
    assert_eq!(
        f.store
            .detail(&f.scope, &f.fence, &f.record.id)
            .await
            .unwrap_err(),
        Error::NotFound
    );
}
#[tokio::test]
async fn owner_management_off_does_not_grant_agents_writes() {
    let mut f = fixture().await;
    sqlx::query("UPDATE memory_item_store_state SET mode='off',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.store.pool).await.unwrap();
    assert_eq!(
        perform(&f, "stale", edit(&f.record)).await.unwrap_err(),
        Error::Conflict
    );
    f.fence.mode = Mode::Off;
    f.fence.policy_epochs = vec![2, 1, 1];
    perform(&f, "owner-off", edit(&f.record)).await.unwrap();
    sqlx::query("UPDATE memory_facade_grants SET actor_kind='agent',token_hash='fixture-agent-hash',read_only=true,revision=2 WHERE id=$1").bind(f.grant).execute(&f.store.pool).await.unwrap();
    f.scope.actor_kind = ActorKind::Agent;
    f.scope.read_only = true;
    f.scope.grant_revision = 2;
    assert_eq!(
        perform(&f, "agent", edit(&f.record)).await.unwrap_err(),
        Error::Denied
    );
}
#[tokio::test]
async fn workspace_promotion_requires_exact_fresh_review() {
    let f = fixture().await;
    let mut e = edit(&f.record);
    e.replacement.applicability = Applicability::Workspace {
        observation: Observation {
            id: Uuid::new_v4(),
            repository_id: f.scope.repository_id.unwrap(),
            workspace_id: Uuid::new_v4(),
            host_id: Uuid::new_v4(),
            commit_oid: None,
            branch_ref: None,
            dirty: true,
            source_sequence: 1,
        },
    };
    e.replacement.provenance_completeness = Completeness::Verified;
    let mut observed = e.replacement.clone();
    observed.id = "observed-workspace".into();
    observed.lineage_id = Uuid::new_v4();
    import(&f, vec![version(observed)]).await.unwrap();
    assert_eq!(
        perform(&f, "unapproved", e.clone()).await.unwrap_err(),
        Error::Denied
    );
    let p = f
        .store
        .preview_applicability(&f.scope, &f.fence, &f.record.id, &e)
        .await
        .unwrap();
    e.applicability_confirmation = Some(Confirmation {
        preview_id: p.id,
        digest: p.digest,
    });
    let mut tampered = e.clone();
    tampered.replacement.content = "Changed after review".into();
    assert_eq!(
        perform(&f, "tampered", tampered).await.unwrap_err(),
        Error::Conflict
    );
    let done = perform(&f, "approved", e).await.unwrap();
    assert!(f
        .store
        .library(&f.scope, &f.fence, Default::default())
        .await
        .unwrap()
        .items
        .is_empty());
    let record = f
        .store
        .detail(&f.scope, &f.fence, &done.item_id)
        .await
        .unwrap()
        .record;
    let mut broad = edit(&record);
    broad.replacement.applicability = f.record.applicability.clone();
    assert_eq!(
        f.store
            .edit(
                &f.scope,
                &f.fence,
                &record.id,
                Uuid::new_v4(),
                "broad",
                broad
            )
            .await
            .unwrap_err(),
        Error::Denied
    );
}
#[tokio::test]
async fn malformed_import_is_atomic_and_legacy_branch_is_never_guessed() {
    let f = fixture().await;
    let mut r = f.record.clone();
    r.id = "legacy-unapproved".into();
    r.lineage_id = Uuid::new_v4();
    r.review_status = "pending".into();
    assert_eq!(
        import(&f, vec![version(r.clone())]).await.unwrap_err(),
        Error::Invalid
    );
    r.applicability = Applicability::Quarantine;
    import(&f, vec![version(r.clone())]).await.unwrap();
    assert_eq!(
        f.store
            .library(&f.scope, &f.fence, Default::default())
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    let inspected = f.store.detail(&f.scope, &f.fence, &r.id).await.unwrap();
    assert_eq!(
        inspected.record.provenance_completeness,
        Completeness::Legacy
    );
    let mut good = f.record.clone();
    good.id = "rollback-good".into();
    good.lineage_id = Uuid::new_v4();
    let mut bad = good.clone();
    bad.id = "rollback-bad".into();
    bad.lineage_id = Uuid::new_v4();
    bad.confidence = "invented".into();
    assert_eq!(
        import(&f, vec![version(good.clone()), version(bad)])
            .await
            .unwrap_err(),
        Error::Invalid
    );
    assert_eq!(
        f.store
            .detail(&f.scope, &f.fence, &good.id)
            .await
            .unwrap_err(),
        Error::NotFound
    );
}
#[tokio::test]
async fn same_adapter_envelope_preserves_real_store_reads_and_edit_receipts() {
    use memory_protocol::memory::{Dispatch, ADAPTER_VERSION};
    let f = fixture().await;
    let request = Dispatch {
        contract_version: ADAPTER_VERSION.into(),
        request_id: Uuid::new_v4(),
        scope: f.scope.clone(),
        fence: f.fence.clone(),
        method: "GET".into(),
        path: "/api/v1/memory/items".into(),
        query: None,
        body: Value::Null,
        idempotency_key: None,
        expected_revision: None,
        stream_cursor: None,
    };
    let reply = f.store.dispatch(request.clone()).await.unwrap();
    assert_eq!(reply.body["items"][0]["record"]["id"], f.record.id);
    let mut filtered = request.clone();
    filtered.query = Some("limit=1&as_of=2026-01-01T00%3A00%3A00Z".into());
    assert_eq!(
        f.store.dispatch(filtered).await.unwrap().body["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let mut patch = request;
    patch.method = "PATCH".into();
    patch.path = format!("/api/v1/memory/items/{}", f.record.id);
    patch.body = serde_json::to_value(edit(&f.record)).unwrap();
    patch.idempotency_key = Some("adapter-edit".into());
    patch.expected_revision = Some("\"1\"".into());
    let reply = f.store.dispatch(patch).await.unwrap();
    assert!(reply.receipt_id.is_some());
}

#[tokio::test]
async fn grant_expiring_during_hydration_cannot_deliver_or_commit() {
    let f = fixture().await;
    sqlx::query("UPDATE memory_facade_grants SET expires_at=clock_timestamp()+interval '250 milliseconds' WHERE id=$1").bind(f.grant).execute(&f.store.pool).await.unwrap();
    let a = f
        .store
        .access(&f.scope, &f.fence, "memory.inspect", false)
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(a.commit().await.unwrap_err(), Error::Denied);
}

#[tokio::test]
async fn policy_epochs_and_watermarks_cannot_move_backwards() {
    let f = fixture().await;
    assert!(sqlx::query(
        "UPDATE memory_item_store_state SET policy_epochs=ARRAY[0,1,1] WHERE binding_id=$1"
    )
    .bind(f.scope.binding_id)
    .execute(&f.store.pool)
    .await
    .is_err());
    assert!(
        sqlx::query("UPDATE memory_item_store_state SET mode='off' WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .execute(&f.store.pool)
            .await
            .is_err()
    );
    assert!(sqlx::query(
        "UPDATE memory_item_store_state SET deletion_watermark=-1 WHERE binding_id=$1"
    )
    .bind(f.scope.binding_id)
    .execute(&f.store.pool)
    .await
    .is_err());
}

#[tokio::test]
async fn concurrent_read_delivery_keeps_revocation_and_restore_fences() {
    async fn waiting(pool: &sqlx::PgPool, count: i64) {
        // Observe PostgreSQL's lock queue before starting the next contender.
        // A delay does not establish ordering on a busy validation host.
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                let blocked: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock'",
                )
                .fetch_one(pool)
                .await
                .unwrap();
                if blocked >= count {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("contenders must enter the database lock queue");
    }
    for restore in [false, true] {
        let f = fixture().await;
        let read_a = f
            .store
            .access(&f.scope, &f.fence, "memory.inspect", false)
            .await
            .unwrap();
        let read_b = f
            .store
            .access(&f.scope, &f.fence, "memory.inspect", false)
            .await
            .unwrap();
        let (pool, binding, grant) = (f.store.pool.clone(), f.scope.binding_id, f.grant);
        let fence = tokio::spawn(async move {
            let mut tx = pool.begin().await.unwrap();
            if restore {
                sqlx::query(
                    "UPDATE memory_item_store_state SET restore_ready=false WHERE binding_id=$1",
                )
                .bind(binding)
                .execute(&mut *tx)
                .await
                .unwrap();
            } else {
                sqlx::query(
                    "UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE id=$1",
                )
                .bind(grant)
                .execute(&mut *tx)
                .await
                .unwrap();
            }
            // A writer may already hold a shared grant lock while waiting on
            // the store row. It may finish before revocation obtains that
            // grant; PostgreSQL has no FIFO ordering across different rows.
            // Record the committed write while the new fence is still held:
            // no successful write may appear only after this boundary.
            let written: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM memory_item_receipts WHERE binding_id=$1 AND idempotency_key='revocation-restore-race')",
            ).bind(binding).fetch_one(&mut *tx).await.unwrap();
            tx.commit().await.unwrap();
            written
        });
        waiting(&f.store.pool, 1).await;
        assert!(!fence.is_finished());
        let (store, scope, expected, record) = (
            f.store.clone(),
            f.scope.clone(),
            f.fence.clone(),
            f.record.clone(),
        );
        let writer = tokio::spawn(async move {
            store
                .edit(
                    &scope,
                    &expected,
                    &record.id,
                    Uuid::new_v4(),
                    "revocation-restore-race",
                    edit(&record),
                )
                .await
        });
        waiting(&f.store.pool, 2).await;
        assert!(!writer.is_finished());
        read_a.commit().await.unwrap();
        assert!(!fence.is_finished());
        read_b.commit().await.unwrap();
        let written_before_fence = fence.await.unwrap();
        assert_eq!(
            writer.await.unwrap().is_ok(),
            written_before_fence,
            "a writer may finish before the fence, never publish after it"
        );
        assert!(f
            .store
            .detail(&f.scope, &f.fence, &f.record.id)
            .await
            .is_err());
        assert!(perform(&f, "after-fence", edit(&f.record)).await.is_err());
    }
}

#[tokio::test]
async fn erasure_fence_wins_over_waiting_writer_and_new_reads() {
    use std::time::Duration;
    let mut f = fixture().await;
    let selector = family::Selector::Item {
        id: f.record.id.clone(),
    };
    let preview = f
        .store
        .preview_erasure(&f.scope, &f.fence, selector.clone())
        .await
        .unwrap();
    let first = f
        .store
        .access(&f.scope, &f.fence, "memory.inspect", false)
        .await
        .unwrap();
    let second = tokio::time::timeout(
        Duration::from_secs(1),
        f.store.access(&f.scope, &f.fence, "memory.inspect", false),
    )
    .await
    .unwrap()
    .unwrap();
    let (store, scope, expected) = (f.store.clone(), f.scope.clone(), f.fence.clone());
    let mut erase = tokio::spawn(async move {
        store
            .fence(
                &scope,
                &expected,
                selector,
                Confirmation {
                    preview_id: preview.id,
                    digest: preview.digest,
                },
                Uuid::new_v4(),
                1,
            )
            .await
    });
    assert!(tokio::time::timeout(Duration::from_millis(100), &mut erase)
        .await
        .is_err());
    let (store, scope, expected, record) = (
        f.store.clone(),
        f.scope.clone(),
        f.fence.clone(),
        f.record.clone(),
    );
    let mut writer = tokio::spawn(async move {
        store
            .edit(
                &scope,
                &expected,
                &record.id,
                Uuid::new_v4(),
                "erase-race",
                edit(&record),
            )
            .await
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut writer)
            .await
            .is_err()
    );
    first.commit().await.unwrap();
    second.commit().await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), erase)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(tokio::time::timeout(Duration::from_secs(3), writer)
        .await
        .unwrap()
        .unwrap()
        .is_err());
    assert!(f
        .store
        .detail(&f.scope, &f.fence, &f.record.id)
        .await
        .is_err());
    f.fence.deletion_watermark = 1;
    assert_eq!(
        f.store
            .detail(&f.scope, &f.fence, &f.record.id)
            .await
            .unwrap_err(),
        Error::NotFound
    );
}
