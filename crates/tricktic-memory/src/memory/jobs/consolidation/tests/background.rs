use super::*;

#[tokio::test]
async fn background_quota_preserves_jobs_honors_reset_and_catches_up() {
    if skip() {
        return;
    }
    for behavior in [5, 6] {
        let f = Fixture::new().await;
        f.fake.behavior.store(behavior, Ordering::SeqCst);
        let first = f.submit(Options::default()).await;
        let second = f.submit(Options::default()).await;
        f.drain().await;
        assert_eq!(f.fake.calls.load(Ordering::SeqCst), 1);
        for id in [first, second] {
            assert_eq!(f.state(id).await.0, "queued");
        }
        let (attempts, retained): (i64, bool) = sqlx::query_as(
            "SELECT sum(attempts)::bigint,bool_and(payload IS NOT NULL) FROM memory_jobs",
        )
        .fetch_one(&f.pool)
        .await
        .unwrap();
        assert_eq!((attempts, retained), (0, true));
        let (known,seconds):(bool,f64)=sqlx::query_as("SELECT reset_known,extract(epoch FROM paused_until-clock_timestamp())::double precision FROM memory_background_accounts")
            .fetch_one(&f.pool).await.unwrap();
        assert_eq!(known, behavior == 6);
        assert!(if known {
            seconds > 7100.0
        } else {
            seconds > 40.0 && seconds <= 60.0
        });
        // Even repeated due jobs cannot dispatch while the account is limited.
        for _ in 0..3 {
            sqlx::query(
                "UPDATE memory_jobs SET available_at=clock_timestamp() WHERE state='queued'",
            )
            .execute(&f.pool)
            .await
            .unwrap();
            f.drain().await;
        }
        assert_eq!(f.fake.calls.load(Ordering::SeqCst), 1);
        sqlx::query("UPDATE memory_background_accounts SET paused_until=clock_timestamp()-interval '1 second'").execute(&f.pool).await.unwrap();
        sqlx::query("UPDATE memory_jobs SET available_at=clock_timestamp() WHERE state='queued'")
            .execute(&f.pool)
            .await
            .unwrap();
        f.fake.behavior.store(0, Ordering::SeqCst);
        f.drain().await;
        // A successful probe clears the circuit. The queued second job catches up.
        sqlx::query("UPDATE memory_jobs SET available_at=clock_timestamp() WHERE state='queued'")
            .execute(&f.pool)
            .await
            .unwrap();
        f.drain().await;
        assert_eq!(f.state(first).await.0, "succeeded");
        assert_eq!(f.state(second).await.0, "succeeded");
        let open:bool=sqlx::query_scalar("SELECT bool_and(paused_until IS NULL AND last_success_at IS NOT NULL) FROM memory_background_accounts").fetch_one(&f.pool).await.unwrap();
        assert!(open);
    }
}

#[tokio::test]
async fn background_terminal_failures_do_not_occupy_admission_capacity() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    sqlx::query("UPDATE memory_job_limits SET max_pending=1")
        .execute(&f.pool)
        .await
        .unwrap();
    let old = f.submit(Options::default()).await;
    sqlx::query("UPDATE memory_jobs SET state='failed',reason='quota' WHERE id=$1")
        .bind(old)
        .execute(&f.pool)
        .await
        .unwrap();
    // Before EX-72 this refused with Backpressure: the same production failure
    // with one slot rather than 256, without discarding the failed job's history.
    let fresh = f.submit(Options::default()).await;
    f.drain().await;
    assert_eq!(f.state(fresh).await.0, "succeeded");
    assert_eq!(f.state(old).await.0, "failed");
}

#[tokio::test]
async fn background_recovery_elects_one_probe_across_workers() {
    if skip() {
        return;
    }
    let f = Fixture::with_provider_timeout(30_000).await;
    f.fake.behavior.store(5, Ordering::SeqCst);
    f.submit(Options::default()).await;
    f.submit(Options::default()).await;
    f.drain().await;
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 1);
    sqlx::query(
        "UPDATE memory_background_accounts SET paused_until=clock_timestamp()-interval '1 second'",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE memory_jobs SET available_at=clock_timestamp() WHERE state='queued'")
        .execute(&f.pool)
        .await
        .unwrap();
    f.fake.behavior.store(2, Ordering::SeqCst);
    let worker = f.worker.clone();
    let mut probe = tokio::spawn(async move { worker.run_one().await });
    // This tests election, not the host's ability to dispatch within five seconds.
    // Fail if the worker ends without reaching the controlled provider barrier.
    tokio::select! {
        _ = f.fake.started.notified() => {}
        result = &mut probe => panic!("probe ended before provider dispatch: {result:?}"),
    }
    assert!(!f.worker.run_one().await.unwrap());
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 2);
    f.fake.release.notify_one();
    probe.await.unwrap().unwrap();
    let open: bool =
        sqlx::query_scalar("SELECT paused_until IS NULL FROM memory_background_accounts")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(open);
}

#[tokio::test]
async fn background_capture_arriving_during_a_pause_catches_up() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let capture = crate::memory::capture::Capture::new(f.store.clone());
    let (_, first) = f.capture().await;
    capture.finalize(&f.scope, &f.fence, first).await.unwrap();
    f.fake.behavior.store(5, Ordering::SeqCst);
    assert_eq!(f.worker.dispatch_learning().await.unwrap(), 1);
    f.drain().await;
    let (_, second) = f.capture().await;
    capture.finalize(&f.scope, &f.fence, second).await.unwrap();
    assert_eq!(f.worker.dispatch_learning().await.unwrap(), 0);
    let pending: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_learning_queue WHERE state='pending'")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(pending, 1);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 1);
    f.fake.behavior.store(0, Ordering::SeqCst);
    sqlx::query(
        "UPDATE memory_background_accounts SET paused_until=clock_timestamp()-interval '1 second'",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE memory_jobs SET available_at=clock_timestamp() WHERE state='queued'")
        .execute(&f.pool)
        .await
        .unwrap();
    f.drain().await;
    assert_eq!(f.worker.dispatch_learning().await.unwrap(), 1);
    f.drain().await;
    let completed:i64=sqlx::query_scalar("SELECT count(*) FROM memory_learning_queue q JOIN memory_jobs j ON j.id=q.job_id WHERE q.kind='memory.consolidate' AND j.state='succeeded'").fetch_one(&f.pool).await.unwrap();
    assert_eq!(completed, 2);
}

#[tokio::test]
async fn background_migration_recovers_retained_refusals_without_erased_payloads() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let retained = f.submit(Options::default()).await;
    let erased = f.submit(Options::default()).await;
    sqlx::query("UPDATE memory_jobs SET state='failed',reason='quota',attempts=1")
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_jobs SET payload=NULL WHERE id=$1")
        .bind(erased)
        .execute(&f.pool)
        .await
        .unwrap();
    let effect = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_job_effects(job_id,checkpoint,effect_id,state) VALUES($1,0,$2,'dispatching')")
        .bind(retained).bind(effect).execute(&f.pool).await.unwrap();
    let migration = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../migrations/20261024010000_memory_background_pause.sql"
    ));
    let recovery = migration
        .split_once("WITH recovered AS (")
        .unwrap()
        .1
        .split_once("ALTER TABLE memory_feedback_judge_queue")
        .unwrap()
        .0;
    sqlx::raw_sql(&format!("WITH recovered AS ({recovery}"))
        .execute(&f.pool)
        .await
        .unwrap();
    let row: (String, i32) = sqlx::query_as("SELECT state,attempts FROM memory_jobs WHERE id=$1")
        .bind(retained)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(row, ("queued".into(), 0));
    let next: Uuid = sqlx::query_scalar("SELECT effect_id FROM memory_job_effects WHERE job_id=$1")
        .bind(retained)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_ne!(next, effect);
    assert_eq!(f.state(erased).await.0, "failed");
    assert_eq!(f.count("memory_jobs").await, 2);
    assert!(f.count("memory_job_events").await >= 4);
}

#[tokio::test]
async fn background_generation_pause_does_not_hold_another_accounts_embedding_step() {
    if skip() {
        return;
    }
    let mut f = Fixture::new().await;
    f.enable_embeddings().await;
    let job = f.submit(Options::default()).await;
    assert!(f.worker.run_one().await.unwrap());
    assert!(f.worker.run_one().await.unwrap());
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 2);
    sqlx::query(
        "UPDATE memory_background_accounts SET paused_until=clock_timestamp()+interval '2 hours'",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    // Distillation and quality have finished. The next step uses a different,
    // unlimited account; a pause of its earlier provider must not block it.
    assert!(f.worker.run_one().await.unwrap());
    assert_eq!(f.state(job).await.0, "succeeded");
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 3);
}

struct ScheduledCall {
    model: Arc<dyn Model>,
    mode: memory_protocol::memory::providers::generation::Mode,
}
#[async_trait::async_trait]
impl jobs::registry::Handler for ScheduledCall {
    async fn execute(
        &self,
        c: &jobs::Context,
        _: &Value,
    ) -> std::result::Result<jobs::registry::Step, jobs::registry::Failure> {
        let input = crate::memory::providers::generation::synthetic(self.mode);
        let result = c
            .model(self.model.as_ref(), self.mode.surface().key(), &input)
            .await?;
        Ok(jobs::registry::Step { done: true, result })
    }
    async fn commit(
        &self,
        _: &mut sqlx::Transaction<'static, sqlx::Postgres>,
        _: &Reference,
        _: &Value,
    ) -> jobs::Result<()> {
        Ok(())
    }
}

async fn scheduled_worker(f: &Fixture) -> jobs::Worker {
    sqlx::query("UPDATE memory_usefulness_grading SET enabled=true WHERE singleton")
        .execute(&f.pool)
        .await
        .unwrap();
    // Promotion audits require the production two-minute policy allowance;
    // this fake replies immediately and never reaches the network.
    sqlx::query("UPDATE memory_provider_policies SET policy=jsonb_set(policy,'{limits,timeout_ms}','120000')")
        .execute(&f.pool).await.unwrap();

    use memory_protocol::memory::providers::{generation::Mode as M, Surface};
    for surface in [Surface::UsefulnessJudge, Surface::PromotionAuditJudge] {
        sqlx::query("INSERT INTO memory_provider_assignments(binding_id,surface,active_revision,active) SELECT binding_id,$2,active_revision,active FROM memory_provider_assignments WHERE binding_id=$1 AND surface='memory.distill_quality_judge'")
            .bind(f.scope.binding_id).bind(surface.key()).execute(&f.pool).await.unwrap();
    }
    let mut registry = jobs::registry::Registry::default();
    for (kind, mode) in [
        ("memory.agent_write_judge", M::Correction),
        ("memory.candidate_judge", M::Quality),
        ("memory.consolidate", M::Distill),
        ("memory.reflect", M::Reflection),
        ("memory.usefulness_judge", M::Usefulness),
        ("memory.auto_promotion_audit", M::PromotionAudit),
    ] {
        registry
            .register(
                jobs::registry::Descriptor {
                    kind,
                    capability: "remember",
                    purpose: jobs::registry::PurposeClass::Learning,
                },
                Arc::new(ScheduledCall {
                    model: f.providers.worker_generation(mode.surface()).unwrap(),
                    mode,
                }),
            )
            .unwrap();
    }
    // Entity calls require the real pre-egress dependency receipt. Keep that
    // safety gate active while exercising the common account recovery path.
    jobs::processing::entities::Entities::new(
        crate::memory::graph::Graph::new(
            f.pool.clone(),
            crate::memory::store::items::AuthoritySelection::OwnedFixture,
        ),
        f.providers.worker_generation(Surface::Distill).unwrap(),
    )
    .register(&mut registry)
    .unwrap();
    jobs::Worker::new(
        f.pool.clone(),
        crate::memory::store::items::AuthoritySelection::OwnedFixture,
        registry,
    )
}
async fn scheduled_submit(f: &Fixture, w: &jobs::Worker, kind: &str) -> Uuid {
    w.submit(memory_protocol::memory::jobs::Submission {
        version: 1,
        kind: kind.into(),
        reference: f.reference.clone(),
        idempotency_key: Uuid::new_v4(),
        payload: Value::Null,
    })
    .await
    .unwrap()
    .id
}

#[tokio::test]
async fn quota_reset_resumes_every_background_kind_without_restart_and_saves_probe_first() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let w = scheduled_worker(&f).await;
    // Usefulness is queued before saves, just as during the production backlog.
    let mut ids = vec![scheduled_submit(&f, &w, "memory.usefulness_judge").await];
    for kind in [
        "memory.consolidate",
        "memory.reflect",
        "memory.entities",
        "memory.auto_promotion_audit",
        "memory.candidate_judge",
        "memory.agent_write_judge",
    ] {
        ids.push(scheduled_submit(&f, &w, kind).await);
    }
    f.fake.behavior.store(5, Ordering::SeqCst);
    assert!(w.run_one().await.unwrap());
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 1);
    assert!(!w.run_one().await.unwrap());
    sqlx::query(
        "UPDATE memory_background_accounts SET paused_until=clock_timestamp()-interval '1 second'",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE memory_jobs SET available_at=clock_timestamp() WHERE state='queued'")
        .execute(&f.pool)
        .await
        .unwrap();
    f.fake.behavior.store(7, Ordering::SeqCst);
    let probe = w.claim().await.unwrap().unwrap();
    assert!(matches!(
        probe.submission.kind.as_str(),
        "memory.agent_write_judge" | "memory.candidate_judge"
    ));
    w.execute(probe).await.unwrap();
    for _ in 0..12 {
        if !w.run_one().await.unwrap() {
            break;
        }
    }
    for id in ids {
        let state = f.state(id).await;
        let kind: String = sqlx::query_scalar("SELECT kind FROM memory_jobs WHERE id=$1")
            .bind(id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
        let details: Value = sqlx::query_scalar("SELECT jsonb_build_object('attempts',attempts,'dispatched',dispatched,'checkpoint',checkpoint) FROM memory_jobs WHERE id=$1")
            .bind(id).fetch_one(&f.pool).await.unwrap();
        assert_eq!(
            state.0,
            "succeeded",
            "{kind}: {state:?}, {details}; calls={}",
            f.fake.calls.load(Ordering::SeqCst)
        );
    }
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 8);
    let open:bool=sqlx::query_scalar("SELECT bool_and(paused_until IS NULL AND probe_until IS NULL) FROM memory_background_accounts").fetch_one(&f.pool).await.unwrap();
    assert!(open);
}

#[tokio::test]
async fn usefulness_call_volume_is_bounded_and_resumes_when_window_expires() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let w = scheduled_worker(&f).await;
    f.fake.behavior.store(7, Ordering::SeqCst);
    sqlx::query("UPDATE memory_usefulness_limits SET requests_per_hour=2,requests_per_day=3")
        .execute(&f.pool)
        .await
        .unwrap();
    // All arrive before any call; claim-time and provider admission still bound them.
    let mut ids = vec![];
    for _ in 0..4 {
        ids.push(scheduled_submit(&f, &w, "memory.usefulness_judge").await);
    }
    for _ in 0..2 {
        assert!(w.run_one().await.unwrap());
    }
    assert!(!w.run_one().await.unwrap());
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 2);
    sqlx::query("UPDATE memory_provider_usage SET created_at=clock_timestamp()-interval '2 hours'")
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(w.run_one().await.unwrap());
    assert!(!w.run_one().await.unwrap());
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 3);
    sqlx::query(
        "UPDATE memory_provider_usage SET created_at=clock_timestamp()-interval '25 hours'",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    assert!(w.run_one().await.unwrap());
    for id in ids {
        let state = f.state(id).await;
        let kind: String = sqlx::query_scalar("SELECT kind FROM memory_jobs WHERE id=$1")
            .bind(id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
        assert_eq!(state.0, "succeeded", "{kind}: {state:?}");
    }
}

#[tokio::test]
async fn local_capacity_refusal_does_not_strand_a_recovery_probe() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let w = scheduled_worker(&f).await;
    let id = scheduled_submit(&f, &w, "memory.agent_write_judge").await;
    f.fake.behavior.store(5, Ordering::SeqCst);
    w.run_one().await.unwrap();
    sqlx::query(
        "UPDATE memory_background_accounts SET paused_until=clock_timestamp()-interval '1 second'",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE memory_jobs SET available_at=clock_timestamp() WHERE id=$1")
        .bind(id)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE memory_provider_policies SET policy=jsonb_set(policy,'{limits,concurrency}','0')",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    w.run_one().await.unwrap();
    let probe:bool=sqlx::query_scalar("SELECT probe_effect IS NOT NULL OR probe_until IS NOT NULL FROM memory_background_accounts").fetch_one(&f.pool).await.unwrap();
    assert!(!probe, "a local refusal must not commit an elected probe");
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 1);
    sqlx::query(
        "UPDATE memory_provider_policies SET policy=jsonb_set(policy,'{limits,concurrency}','4')",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE memory_jobs SET available_at=clock_timestamp() WHERE id=$1")
        .bind(id)
        .execute(&f.pool)
        .await
        .unwrap();
    f.fake.behavior.store(7, Ordering::SeqCst);
    w.run_one().await.unwrap();
    assert_eq!(f.state(id).await.0, "succeeded");
}

#[tokio::test]
async fn usefulness_two_attempt_reservations_reproduce_six_per_hour_then_allow_sixty() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let w = scheduled_worker(&f).await;
    f.fake.behavior.store(7, Ordering::SeqCst);
    sqlx::query(
        "UPDATE memory_provider_policies SET policy=jsonb_set(policy,'{limits,max_attempts}','2')",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    let limits: (i32, i32) =
        sqlx::query_as("SELECT requests_per_hour,requests_per_day FROM memory_usefulness_limits")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(limits, (120, 1440));
    sqlx::query("UPDATE memory_usefulness_limits SET requests_per_hour=12,requests_per_day=100")
        .execute(&f.pool)
        .await
        .unwrap();
    for _ in 0..61 {
        scheduled_submit(&f, &w, "memory.usefulness_judge").await;
    }
    for _ in 0..6 {
        assert!(w.run_one().await.unwrap());
    }
    assert!(!w.run_one().await.unwrap());
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 6);
    sqlx::query("UPDATE memory_usefulness_limits SET requests_per_hour=$1,requests_per_day=$2")
        .bind(limits.0)
        .bind(limits.1)
        .execute(&f.pool)
        .await
        .unwrap();
    for _ in 6..60 {
        assert!(w.run_one().await.unwrap());
    }
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 60);
    assert!(!w.run_one().await.unwrap());
    let reserved:i64=sqlx::query_scalar("SELECT sum(requests_reserved)::bigint FROM memory_provider_usage WHERE surface='memory.usefulness_judge'").fetch_one(&f.pool).await.unwrap();
    assert_eq!(reserved, 120);
    // Rolling admission resumes automatically; no queue reset or owner action.
    sqlx::query("UPDATE memory_provider_usage SET created_at=clock_timestamp()-interval '2 hours'")
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(w.run_one().await.unwrap());
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 61);
}

#[tokio::test]
async fn usefulness_aged_work_gets_a_slot_without_displacing_all_save_runners() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let w = scheduled_worker(&f).await;
    f.fake.behavior.store(7, Ordering::SeqCst);
    let old = scheduled_submit(&f, &w, "memory.usefulness_judge").await;
    sqlx::query(
        "UPDATE memory_jobs SET created_at=clock_timestamp()-interval '2 hours' WHERE id=$1",
    )
    .bind(old)
    .execute(&f.pool)
    .await
    .unwrap();
    let save = scheduled_submit(&f, &w, "memory.agent_write_judge").await;
    let another = scheduled_submit(&f, &w, "memory.usefulness_judge").await;
    sqlx::query("UPDATE memory_job_limits SET concurrency=2")
        .execute(&f.pool)
        .await
        .unwrap();
    let first = w.claim().await.unwrap().unwrap();
    assert_eq!(first.id, old);
    let second = w.claim().await.unwrap().unwrap();
    assert_eq!(second.id, save);
    assert!(w.claim().await.unwrap().is_none());
    w.execute(first).await.unwrap();
    w.execute(second).await.unwrap();
    assert!(w.run_one().await.unwrap());
    assert_eq!(f.state(another).await.0, "succeeded");
}

#[tokio::test]
async fn expired_capture_counts_and_is_kept_only_while_its_content_exists() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let capture = crate::memory::capture::Capture::new(f.store.clone());
    let (_, kept) = f.capture().await;
    capture.finalize(&f.scope, &f.fence, kept).await.unwrap();
    let (erased, gone) = f.capture().await;
    capture.finalize(&f.scope, &f.fence, gone).await.unwrap();
    sqlx::query("UPDATE memory_learning_queue SET expires_at=clock_timestamp()-interval '1 second' WHERE kind='memory.consolidate'")
        .execute(&f.pool).await.unwrap();
    f.worker.dispatch_background().await.unwrap();
    let pipeline = || async {
        crate::memory::health::Health::new(f.store.clone())
            .health(&f.scope, &f.fence, true)
            .await
            .unwrap()["components"]["pipeline"]
            .clone()
    };
    let before = pipeline().await;
    assert_eq!(before["learning_expired"], 2);
    assert_eq!(before["expired_captures_unsaved"], 2);
    f.erase(erased.sources[0].lineage, None).await;
    let after = pipeline().await;
    assert_eq!(after["learning_expired"], 2);
    assert_eq!(after["expired_captures_unsaved"], 1);
    // Past retention, only the capture that still holds content keeps its row.
    sqlx::query("UPDATE memory_learning_queue SET expires_at=now()-interval '31 days',payload=payload||jsonb_build_object('abandoned_at',now()-interval '31 days')")
        .execute(&f.pool).await.unwrap();
    f.worker.dispatch_background().await.unwrap();
    let left: Vec<Uuid> = sqlx::query_scalar(
        "SELECT h.source_id FROM memory_learning_queue q JOIN memory_capture_handoffs h ON h.id::text=q.subject",
    )
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(left, [kept]);
    assert_eq!(pipeline().await["expired_captures_unsaved"], 1);
}
