use super::*;
async fn report(f: &Fixture) -> Value {
    let now = time::OffsetDateTime::now_utc();
    sqlx::query_scalar(include_str!("../../quality/grade_lifecycle.sql"))
        .bind(f.scope.binding_id)
        .bind(now - time::Duration::days(1))
        .bind(now)
        .bind(&f.scope.sensitivities)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}
#[tokio::test]
async fn grade_lifecycle_accounts_for_missing_final_queue_unknown_and_exclusion() {
    let f = fixture().await;
    import_memory(&f).await;
    recall(&f).await;
    // Use the actual receipt but mark this fixture as automatic delivery.
    sqlx::query("UPDATE memory_retrieval_receipts SET hook=true,confirmed_at=now(),emitted_positions=ARRAY[1]")
        .execute(&f.pool)
        .await
        .unwrap();
    let open = report(&f).await;
    assert_eq!(open["eligible"], 1);
    assert_eq!(open["final"], 0);
    assert_eq!(open["reasons"]["missing_final_handoff"], 1);
    assert!(open["independently_reviewed"].is_null());
    assert!(open["independent_daily_precision"].is_null());
    let handoff = final_handoff(&f).await;
    assert_eq!(report(&f).await["queued"], 1);
    let fake = UsefulnessJudge::new(3);
    let worker = worker(&f, fake.clone()).await;
    worker.dispatch_learning().await.unwrap();
    assert_eq!(report(&f).await["submitted"], 1);
    assert!(worker.run_one().await.unwrap());
    let graded = report(&f).await;
    assert_eq!(graded["judged"], 1);
    assert_eq!(graded["unknown"], 1);
    assert_eq!(graded["reasons"]["insufficient_evidence"], 1);
    assert_eq!(graded["owner_reviewed"], 0);
    assert_eq!(graded["lineage"][0]["model"], "synthetic-judge");
    assert_eq!(
        graded["lineage"][0]["rubric_sha256"]
            .as_str()
            .unwrap()
            .len(),
        64
    );
    assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
    assert!(!worker.run_one().await.unwrap());
    assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
    sqlx::query("UPDATE memory_capture_sources SET excluded=true WHERE id=(SELECT source_id FROM memory_capture_handoffs WHERE id=$1)")
        .bind(handoff.id).execute(&f.pool).await.unwrap();
    let excluded = report(&f).await;
    assert_eq!(excluded["eligible"], 0);
    assert_eq!(excluded["judged"], 0);
    assert_eq!(excluded["reasons"]["excluded_or_erased_source"], 1);
    assert_eq!(excluded["lineage"], json!([]));
}
#[tokio::test]
async fn grade_lifecycle_distinguishes_quota_and_terminal_failure() {
    for (behavior, reason) in [(6, "quota_pause"), (1, "failed_judge")] {
        let f = fixture().await;
        import_memory(&f).await;
        recall(&f).await;
        sqlx::query("UPDATE memory_retrieval_receipts SET hook=true,confirmed_at=now(),emitted_positions=ARRAY[1]")
            .execute(&f.pool)
            .await
            .unwrap();
        final_handoff(&f).await;
        let worker = worker(&f, UsefulnessJudge::new(behavior)).await;
        worker.dispatch_learning().await.unwrap();
        worker.run_one().await.unwrap();
        let value = report(&f).await;
        assert_eq!(value["reasons"][reason], 1, "{value}");
        assert_eq!(value["judged"], 0);
        assert_eq!(value["ungraded"], 1);
    }
}
#[tokio::test]
async fn grade_lifecycle_separates_a_waiting_grade_from_a_recent_one() {
    let mut f = fixture().await;
    import_memory(&f).await;
    recall(&f).await;
    final_handoff(&f).await;
    // A second session gets the same memory while that grade is pending.
    super::session_attribution::next_session(&mut f).await;
    let shown = recall(&f).await;
    sqlx::query("UPDATE memory_retrieval_receipts SET hook=true,confirmed_at=now(),emitted_positions=ARRAY[1] WHERE id=$1")
        .bind(shown["recall_id"].as_str().unwrap().parse::<Uuid>().unwrap())
        .execute(&f.pool)
        .await
        .unwrap();
    final_handoff(&f).await;
    assert_eq!(queue_count(&f).await, 1);
    let worker = worker(&f, UsefulnessJudge::new(0)).await;
    assert_eq!(
        report(&f).await["reasons"],
        json!({"waiting_for_shared_grade":1})
    );
    assert_eq!(worker.dispatch_learning().await.unwrap(), 1);
    assert_eq!(
        report(&f).await["reasons"],
        json!({"waiting_for_shared_grade":1})
    );
    assert!(worker.run_one().await.unwrap());
    assert_eq!(report(&f).await["reasons"], json!({"graded_recently":1}));
}
