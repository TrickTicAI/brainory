use super::*;

#[tokio::test]
async fn save_reserved_slots_are_bounded_and_backpressure_is_recorded() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let mut registry = registry::Registry::default();
    for kind in [
        "memory.consolidate",
        "memory.agent_write_judge",
        "memory.candidate_judge",
    ] {
        registry
            .register(
                Descriptor {
                    kind,
                    capability: "remember",
                    purpose: PurposeClass::Learning,
                },
                Arc::new(Success),
            )
            .unwrap();
    }
    let w = Worker::new(f.pool.clone(), AuthoritySelection::OwnedFixture, registry);
    // Model a recovered backlog above today's ordinary limit.
    for _ in 0..3 {
        w.submit(request(&f)).await.unwrap();
    }
    sqlx::query("UPDATE memory_job_limits SET max_pending=1")
        .execute(&f.pool)
        .await
        .unwrap();
    for i in 0..32 {
        let mut s = request(&f);
        s.kind = if i % 2 == 0 {
            "memory.agent_write_judge"
        } else {
            "memory.candidate_judge"
        }
        .into();
        w.submit(s).await.unwrap();
    }
    let mut s = request(&f);
    s.kind = "memory.candidate_judge".into();
    assert_eq!(w.submit(s).await.unwrap_err(), Error::Backpressure);
    assert_eq!(
        w.submit(request(&f)).await.unwrap_err(),
        Error::Backpressure
    );
    let skips: i64 = sqlx::query_scalar(
        "SELECT sum(skips)::bigint FROM memory_job_admission_skips WHERE reason='backpressure'",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(skips, 2);
    let c = w.claim().await.unwrap().unwrap();
    assert_ne!(c.submission.kind, "memory.consolidate");
}
