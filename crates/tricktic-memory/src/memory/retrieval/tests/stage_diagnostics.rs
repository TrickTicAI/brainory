use super::*;

#[tokio::test]
async fn stage_diagnostics_persist_whole_deadline_and_recover_after_database_block() {
    let (pool, _scratch) = crate::db::scratch::ScratchDatabase::migrated("recallstage").await;
    let f = empty_fixture_with_pool(pool).await;
    import(&f, vec![version(f.record.clone())]).await.unwrap();
    let mut writer = f.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE memory_item_versions IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *writer)
        .await
        .unwrap();
    let failed = f.retrieval.recall(&f.scope, &f.fence, query(), false).await;
    writer.rollback().await.unwrap();
    assert_eq!(failed.unwrap_err(), Error::Timeout);
    let (outcome, class, timing): (String, String, Value) = sqlx::query_as(
        "SELECT outcome,failure_class,timing FROM memory_recall_observations WHERE binding_id=$1",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!((outcome.as_str(), class.as_str()), ("failed", "timeout"));
    assert_eq!(timing["deadline_exhausted"], true);
    assert_eq!(timing["last_stage"], "candidate_sql");
    assert!(timing["stages_ms"]["candidate_sql"].as_f64().unwrap() > 1000.0);
    assert_eq!(timing["attempts"], 1);
    // No query text, scope identifiers, source content or exception text.
    let text = timing.to_string();
    for private in [
        &query().query,
        &f.record.id,
        &f.scope.binding_id.to_string(),
    ] {
        assert!(!text.contains(private));
    }
    let reply = f
        .retrieval
        .recall(&f.scope, &f.fence, query(), false)
        .await
        .unwrap();
    assert!(!reply["items"].as_array().unwrap().is_empty());
    let recovered: Value = sqlx::query_scalar(
        "SELECT timing FROM memory_recall_observations WHERE binding_id=$1 ORDER BY created_at DESC LIMIT 1")
        .bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
    assert_eq!(recovered["deadline_exhausted"], false);
    assert_eq!(recovered["last_stage"], "delivery");
    assert_eq!(recovered["attempts"], 1);
    eprintln!("MEM86_BLOCKED_CANDIDATE_TIMING {timing}");
}

#[tokio::test]
async fn delivery_graph_timeout_keeps_atomic_receipts_and_original_deadline() {
    let (pool, _scratch) = crate::db::scratch::ScratchDatabase::migrated("delivery").await;
    let mut f = empty_fixture_with_pool(pool).await;
    f.scope.scope_type = "global_user".into();
    f.scope.repository_id = None;
    f.record.scope_type = "global_user".into();
    f.record.applicability = Applicability::OwnerPreference;
    sqlx::query(
        "UPDATE memory_facade_bindings SET scope_type='global_user',repository_id=NULL WHERE id=$1",
    )
    .bind(f.scope.binding_id)
    .execute(&f.pool)
    .await
    .unwrap();
    import(&f, vec![version(f.record.clone())]).await.unwrap();
    let mut writer = f.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE memory_graph_relations IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *writer)
        .await
        .unwrap();
    let result = f.retrieval.recall(&f.scope, &f.fence, query(), false).await;
    writer.rollback().await.unwrap();
    assert_eq!(result.unwrap_err(), Error::Timeout);
    let receipts: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_receipts WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(receipts, 0, "cancelled delivery published a receipt");
    let timing: Value =
        sqlx::query_scalar("SELECT timing FROM memory_recall_observations WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(timing["last_stage"], "delivery_graph");
    assert_eq!(timing["deadline_exhausted"], true);
    let reply = f
        .retrieval
        .recall(&f.scope, &f.fence, query(), false)
        .await
        .unwrap();
    assert!(!reply["items"].as_array().unwrap().is_empty());
    let receipts: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_receipts WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(receipts, 1);
}
