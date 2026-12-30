use super::*;
use crate::memory::store::items::{family::Selector, Confirmation, Edit};
#[tokio::test]
async fn correction_before_dispatch_fences_old_work_and_new_preview_covers_successor() {
    let f = Fixture::new(2).await;
    let revision = f.ready(256).await;
    let run = id(&f.activate(revision).await);
    let mut replacement = f.records[0].clone();
    replacement.content = "Owner corrected synthetic fact".into();
    let updated = f
        .store
        .edit(
            &f.scope,
            &f.fence,
            &replacement.id,
            Uuid::new_v4(),
            "correction",
            Edit {
                expected_revision: 1,
                replacement: replacement.clone(),
                applicability_confirmation: None,
            },
        )
        .await
        .unwrap();
    let before = f.fake.calls.load(Ordering::SeqCst);
    f.service.pump(&f.scope, &f.fence, run).await.unwrap();
    f.drain().await;
    let status = f.status(run).await;
    assert_eq!(status["progress"]["skipped"], 1);
    assert_eq!(status["current_missing_vectors"], 1);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 1);
    let fix = id(&f.activate(revision).await);
    f.drain().await;
    assert_eq!(f.status(fix).await["current_missing_vectors"], 0);
    let old: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_vectors WHERE item_id=$1")
            .bind(&f.records[0].id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(old, 0);
    let current: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_vectors WHERE item_id=$1")
            .bind(&updated.item_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(current, 1);
    assert_eq!(
        f.store
            .history(&f.scope, &f.fence, &updated.item_id, Default::default())
            .await
            .unwrap()
            .items
            .len(),
        2
    );
}
#[tokio::test]
async fn erased_inflight_sources_late_results_and_old_index_restore_cannot_resurrect() {
    let mut f = Fixture::new(1).await;
    let revision = f.ready(256).await;
    let run = id(&f.activate(revision).await);
    let selector = Selector::Item {
        id: f.records[0].id.clone(),
    };
    let preview = f
        .store
        .preview_erasure(&f.scope, &f.fence, selector.clone())
        .await
        .unwrap();
    let ledger = Uuid::new_v4();
    f.fake.behavior.store(3, Ordering::SeqCst);
    let claim = f.worker.claim().await.unwrap().unwrap();
    let worker = f.worker.clone();
    let executing = tokio::spawn(async move { worker.execute(claim).await });
    tokio::time::timeout(std::time::Duration::from_secs(5), f.fake.started.notified())
        .await
        .unwrap();
    // The fence serializes behind an already admitted, bounded call. Once it
    // commits, neither that result nor any restored copy can become readable.
    {
        let erasing = f.store.fence(
            &f.scope,
            &f.fence,
            selector,
            Confirmation {
                preview_id: preview.id,
                digest: preview.digest,
            },
            ledger,
            1,
        );
        tokio::pin!(erasing);
        // Let the call end only once the erasure is in line for its lock. After
        // a fixed wait the job could still commit first on a busy host.
        let in_line = async {
            while !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock')",
            )
            .fetch_one(&f.pool)
            .await
            .unwrap()
            {
                tokio::task::yield_now().await;
            }
        };
        tokio::select! {
            _ = &mut erasing => panic!("the erasure did not wait for the admitted call"),
            () = in_line => {}
        }
        f.fake.release.notify_one();
        erasing.await.unwrap();
    }
    let _ = executing.await.unwrap();
    f.fence.deletion_watermark = 1;
    assert!(f
        .service
        .verify_absent(&f.scope, &f.fence, ledger)
        .await
        .unwrap());
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_vectors")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    let status = f.status(run).await;
    assert_eq!(status["state"], "needs_refresh");
    assert_ne!(
        f.call(
            "POST",
            &format!("/reindexes/{run}/resume"),
            status["revision"].as_i64().unwrap(),
            Value::Null
        )
        .await
        .status,
        200
    );
    let space = serde_json::to_value(&status["space"]["encoding"]).unwrap();
    assert!(sqlx::query("INSERT INTO memory_retrieval_vectors(tenant_id,item_id,item_revision,model_space,embedding) VALUES($1,$2,1,$3,$4)").bind(f.scope.tenant_id).bind(&f.records[0].id).bind(space).bind(vec![1.0f64;256]).execute(&f.pool).await.is_err());
    assert!(f
        .service
        .erase_batch(&f.scope, &f.fence, ledger)
        .await
        .unwrap());
    f.service.restore_barrier(&f.scope, &f.fence).await.unwrap();
    let checkpoint: (bool, bool) = sqlx::query_as(
        "SELECT bool_and(source IS NULL),bool_and(item_id IS NULL) FROM memory_embedding_work",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(checkpoint, (true, true));
    assert!(f.worker.claim().await.unwrap().is_none());
}
#[tokio::test]
async fn grant_change_inflight_rejects_late_vectors_and_resumed_source_copies() {
    let mut f = Fixture::new(1).await;
    let revision = f.ready(256).await;
    let run = id(&f.activate(revision).await);
    f.fake.behavior.store(3, Ordering::SeqCst);
    let claim = f.worker.claim().await.unwrap().unwrap();
    let worker = f.worker.clone();
    let executing = tokio::spawn(async move { worker.execute(claim).await });
    tokio::time::timeout(std::time::Duration::from_secs(5), f.fake.started.notified())
        .await
        .unwrap();
    {
        let changed = sqlx::query("UPDATE memory_facade_grants SET sensitivities=ARRAY['internal'],revision=revision+1 WHERE id=$1")
            .bind(f.grant).execute(&f.pool);
        tokio::pin!(changed);
        // An admitted call holds the grant until it finishes. The queued
        // exclusion then wins before the handler can commit its late vector.
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(25), &mut changed)
                .await
                .is_err()
        );
        f.fake.release.notify_one();
        changed.await.unwrap();
    }
    let _ = executing.await.unwrap();
    f.scope.grant_revision += 1;
    f.scope.sensitivities = vec!["internal".into()];
    let vectors: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_vectors")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(vectors, 0);
    let status = f.status(run).await;
    assert_eq!(status["state"], "needs_refresh");
    assert_eq!(status["selection"], Value::Null);
    assert_ne!(
        f.call(
            "POST",
            &format!("/reindexes/{run}/resume"),
            status["revision"].as_i64().unwrap(),
            Value::Null
        )
        .await
        .status,
        200
    );
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 2);
    assert!(f.worker.claim().await.unwrap().is_none());
    assert!(sqlx::query("INSERT INTO memory_retrieval_vectors(tenant_id,item_id,item_revision,model_space,embedding) VALUES($1,$2,1,$3,$4)")
        .bind(f.scope.tenant_id).bind(&f.records[0].id).bind(&status["space"]["encoding"])
        .bind(vec![1.0f64;256]).execute(&f.pool).await.is_err());
}

#[tokio::test]
async fn policy_change_fences_queued_work_and_rejects_unqualified_restored_vectors() {
    let mut f = Fixture::new(2).await;
    let revision = f.ready(256).await;
    let run = id(&f.activate(revision).await);
    let first = f.worker.claim().await.unwrap().unwrap();
    f.worker.execute(first).await.unwrap();
    let vector: (String, i64, Value, Vec<f64>) = sqlx::query_as(
        "SELECT item_id,item_revision,model_space,embedding FROM memory_retrieval_vectors",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE memory_item_store_state SET policy_epochs=ARRAY[2,1,1],permission_revision=permission_revision+1 WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.policy_epochs = vec![2, 1, 1];
    f.fence.permission_revision = 2;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_vectors")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    assert!(f.worker.claim().await.unwrap().is_none());
    assert_eq!(f.status(run).await["state"], "needs_refresh");
    assert!(sqlx::query("INSERT INTO memory_retrieval_vectors(tenant_id,item_id,item_revision,model_space,embedding) VALUES($1,$2,$3,$4,$5)").bind(f.scope.tenant_id).bind(vector.0).bind(vector.1).bind(vector.2).bind(vector.3).execute(&f.pool).await.is_err());
}
#[tokio::test]
async fn workspace_policy_and_sensitive_sources_are_excluded_before_preview_or_egress() {
    let f = Fixture::new(1).await;
    let revision = f.ready(256).await;
    let mut record = domain::tests::record();
    record.id = "workspace-record".into();
    record.scope_id = f.scope.upstream_project_id.clone();
    record.sensitivity = "normal".into();
    let observation = domain::Observation {
        id: Uuid::new_v4(),
        repository_id: f.scope.repository_id.unwrap(),
        workspace_id: Uuid::new_v4(),
        host_id: Uuid::new_v4(),
        commit_oid: Some("a".repeat(40)),
        branch_ref: Some("refs/heads/synthetic".into()),
        dirty: false,
        source_sequence: 1,
    };
    record.applicability = domain::Applicability::Workspace {
        observation: observation.clone(),
    };
    record.provenance_completeness = domain::Completeness::Verified;
    let source = domain::Source {
        id: "workspace-source".into(),
        incarnation_id: Uuid::new_v4(),
        source_type: "run".into(),
        source_id: "synthetic-workspace".into(),
        trust_tier: "owner".into(),
        source_authority: "owner".into(),
        excerpt_ref: None,
        evidence_note: None,
        metadata: json!({}),
        created_at: "2026-01-01T00:00:00Z".into(),
        extensions: Default::default(),
    };
    f.store
        .import_fixture(
            &f.scope,
            &f.fence,
            crate::memory::store::items::fixture::FixturePage {
                schema: domain::FIXTURE_SCHEMA.into(),
                source_revision: domain::SOURCE_REVISION.into(),
                snapshot_revision: 1,
                deletion_watermark: 0,
                items: vec![domain::Version {
                    record,
                    sources: vec![source],
                    recorded_until: None,
                    successor_id: None,
                }],
                erased: vec![],
                next_after: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(f.preview(revision).await["work"]["eligible_items"], 1);
    let preview=f.ok("POST","/reindex-preview",0,json!({"assignment_revision":revision,"selection":{"workspace_id":observation.workspace_id,"observation_id":observation.id,"item_ids":[]}})).await;
    assert_eq!(preview["work"]["eligible_items"], 2);
    sqlx::query("UPDATE memory_facade_grants SET sensitivities=ARRAY['internal'],revision=revision+1 WHERE id=$1").bind(f.grant).execute(&f.pool).await.unwrap();
    let request = f.request(
        "POST",
        "/api/memory/v1/embeddings/reindexes",
        0,
        confirm(&preview),
    );
    assert_ne!(f.service.dispatch(request).await.status, 200);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 1);
}

/// EX-301: a preview that takes the project's policy row before the account's
/// ends in a deadlock with a limit change, which takes the account's first.
#[tokio::test]
async fn a_preview_and_a_limit_change_lock_the_policy_rows_in_one_order() {
    async fn lock_waiters(pool: &PgPool, expected: i64) {
        for _ in 0..12_000 {
            let waiting: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock'")
                .fetch_one(pool).await.unwrap();
            if waiting == expected {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("{expected} sessions never waited for a lock");
    }
    const LOCK: &str = "SELECT 1 FROM memory_provider_policies WHERE scope_id=$1 FOR UPDATE";
    let f = Fixture::new(1).await;
    let revision = f.ready(256).await;
    let mut hold = f.pool.begin().await.unwrap();
    sqlx::query(LOCK)
        .bind(f.scope.binding_id)
        .execute(&mut *hold)
        .await
        .unwrap();
    let request = f.request(
        "POST",
        "/api/memory/v1/embeddings/reindex-preview",
        0,
        json!({"assignment_revision":revision,"selection":Selection::default()}),
    );
    let (preview, change, ()) = tokio::join!(
        f.service.dispatch(request),
        async {
            lock_waiters(&f.pool, 1).await;
            let mut tx = f.pool.begin().await.unwrap();
            for scope in [f.scope.tenant_id, f.scope.binding_id] {
                sqlx::query(LOCK).bind(scope).execute(&mut *tx).await?;
            }
            tx.commit().await
        },
        async {
            lock_waiters(&f.pool, 2).await;
            hold.commit().await.unwrap();
        }
    );
    assert_eq!(preview.status, 200, "{}", preview.body);
    change.unwrap();
}
