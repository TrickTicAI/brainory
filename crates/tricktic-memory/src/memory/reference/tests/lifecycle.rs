use super::*;
#[tokio::test]
async fn exclusions_erasure_late_jobs_and_restore_cannot_resurrect_selected_git_copies() {
    if skip() {
        return;
    }
    let mut f = fixture().await;
    let job = f.queue().await;
    f.finish(job).await;
    let previous = f.refs.status(&f.scope, &f.fence).await.unwrap();
    let archived =
        sqlx::query("SELECT * FROM memory_reference_entries WHERE snapshot_id=$1 LIMIT 1")
            .bind(job)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let key = archived.try_get::<String, _>("key").unwrap();
    let kind = archived.try_get::<String, _>("kind").unwrap();
    let path = archived.try_get::<String, _>("source_path").unwrap();
    let payload = archived.try_get::<Value, _>("payload").unwrap();
    let queued = f.queue().await;
    f.refs
        .exclusions(&f.scope, &f.fence, 1, vec!["docs/decisions".into()], false)
        .await
        .unwrap();
    assert!(!f.worker.run_one().await.unwrap());
    assert_eq!(
        f.worker
            .status(&f.scope, &f.fence, queued)
            .await
            .unwrap()
            .state,
        "cancelled"
    );
    assert!(f
        .refs
        .entries(
            &f.scope,
            &f.fence,
            job,
            previous["snapshot_revision"].as_i64().unwrap(),
            None
        )
        .await
        .is_err());
    f.source.revision = 2;
    // A generic worker submission cannot substitute exclusions before Git I/O.
    let commits = f
        .refs
        .observe(&f.scope, &f.fence, &f.checkout)
        .await
        .unwrap();
    let forged = f.worker.submit(memory_protocol::memory::jobs::Submission {
        version: memory_protocol::memory::jobs::VERSION,
        kind: "memory.reference_refresh".into(),
        idempotency_key: Uuid::new_v4(),
        reference: f.reference(),
        payload: json!({"identity":f.checkout.identity(),"commits":commits,"excluded_paths":[]}),
    }).await.unwrap();
    assert!(f.worker.run_one().await.unwrap());
    let rejected = f
        .worker
        .status(&f.scope, &f.fence, forged.id)
        .await
        .unwrap();
    assert_ne!(rejected.state, "succeeded");
    assert!(!rejected.dispatched);
    let next = f.queue().await;
    f.finish(next).await;
    let entries: Vec<Value> =
        sqlx::query_scalar("SELECT payload FROM memory_reference_entries WHERE snapshot_id=$1")
            .bind(next)
            .fetch_all(&f.pool)
            .await
            .unwrap();
    assert!(!entries.iter().any(|e| e["anchor"]["path"]
        .as_str()
        .is_some_and(|p| p.starts_with("docs/decisions"))));
    assert_eq!(
        f.refs.status(&f.scope, &f.fence).await.unwrap()["freshness"],
        "partial"
    );
    let ledger = Uuid::new_v4();
    assert!(f
        .refs
        .erase_batch(&f.scope, &f.fence, ledger)
        .await
        .is_err());
    let late = f.queue().await;
    sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id,source_incarnation) VALUES($1,$2,$3,1,$4,$5)").bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(ledger).bind(f.source.lineage).bind(f.source.incarnation).execute(&f.pool).await.unwrap();
    sqlx::query("UPDATE memory_item_store_state SET deletion_watermark=1,restore_ready=false WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.deletion_watermark = 1;
    assert!(f.refs.status(&f.scope, &f.fence).await.is_err());
    assert!(!f.worker.run_one().await.unwrap());
    assert!(f.worker.status(&f.scope, &f.fence, late).await.is_err());
    assert_ne!(
        sqlx::query_scalar::<_, String>("SELECT state FROM memory_jobs WHERE id=$1")
            .bind(late)
            .fetch_one(&f.pool)
            .await
            .unwrap(),
        "succeeded"
    );
    assert!(f
        .refs
        .apply_restore_ledger(&f.scope, &f.fence, 0)
        .await
        .is_err());
    f.refs
        .apply_restore_ledger(&f.scope, &f.fence, 1)
        .await
        .unwrap();
    // D9 is a separate registered family in the shared export/erasure closure.
    for _ in 0..10 {
        if f.worker
            .erase_batch(&f.scope, &f.fence, ledger)
            .await
            .unwrap()
        {
            break;
        }
    }
    assert!(f
        .worker
        .verify_absent(&f.scope, &f.fence, ledger)
        .await
        .unwrap());
    assert!(f
        .refs
        .verify_absent(&f.scope, &f.fence, ledger)
        .await
        .unwrap());
    assert!(f
        .refs
        .erase_batch(&f.scope, &f.fence, ledger)
        .await
        .unwrap());
    // Simulate an old archive's copied row returning while the trusted ledger survives.
    sqlx::query("INSERT INTO memory_reference_entries(snapshot_id,key,kind,source_path,payload) VALUES($1,$2,$3,$4,$5)").bind(job).bind(&key).bind(&kind).bind(&path).bind(payload).execute(&f.pool).await.unwrap();
    assert!(!f
        .refs
        .verify_absent(&f.scope, &f.fence, ledger)
        .await
        .unwrap());
    f.refs
        .apply_restore_ledger(&f.scope, &f.fence, 1)
        .await
        .unwrap();
    assert!(f
        .refs
        .verify_absent(&f.scope, &f.fence, ledger)
        .await
        .unwrap());
    sqlx::query("UPDATE memory_item_store_state SET restore_ready=true WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        f.refs.status(&f.scope, &f.fence).await.unwrap()["freshness"],
        "unavailable"
    );
    assert!(f
        .refs
        .observe(&f.scope, &f.fence, &f.checkout)
        .await
        .is_err());
    assert!(
        f.refs.export_page(&f.scope, &f.fence, None).await.unwrap()["snapshots"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let mut registry = jobs::family::Registry::default();
    f.refs.register_family(&mut registry).unwrap();
    assert!(registry.require(&[family::FAMILY]).is_ok());
    assert!(f.worker.status(&f.scope, &f.fence, late).await.is_ok());
    assert!(f.worker.status(&f.scope, &f.fence, queued).await.is_ok());
    assert!(f.root.path().join("repo/.git").exists());
    assert_eq!(
        git_cmd(
            &f.root.path().join("repo"),
            &["show", "refs/heads/main:docs/decisions/001-fixture.md"]
        )
        .lines()
        .next(),
        Some("# ADR 001: Fixture")
    );
    f.pool.close().await;
}
