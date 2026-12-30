use super::*;
#[tokio::test]
async fn duplicate_admission_and_conflicting_payload() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let s = request(&f);
    let r = f.worker.submit(s.clone()).await.unwrap();
    assert_eq!(r, f.worker.submit(s.clone()).await.unwrap());
    let mut bad = s.clone();
    bad.payload = Value::Null;
    assert_eq!(f.worker.submit(bad).await.unwrap_err(), Error::Conflict);
    f.worker.run_one().await.unwrap();
    let completed = f.worker.status(&f.scope, &f.fence, r.id).await.unwrap();
    assert_eq!(completed.state, "succeeded");
    assert_eq!(completed.checkpoint, 1);
    assert_eq!(f.worker.submit(s).await.unwrap().id, r.id);
    assert!(!f.worker.run_one().await.unwrap());
}
#[tokio::test]
async fn admission_and_concurrency_bounded_across_workers() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    sqlx::query("UPDATE memory_job_limits SET max_pending=2,concurrency=1")
        .execute(&f.pool)
        .await
        .unwrap();
    let (a, b) = tokio::join!(f.worker.submit(request(&f)), f.worker.submit(request(&f)));
    a.unwrap();
    b.unwrap();
    assert_eq!(
        f.worker.submit(request(&f)).await.unwrap_err(),
        Error::Backpressure
    );
    let other = worker(f.pool.clone(), Arc::new(Success));
    let (a, b) = tokio::join!(f.worker.claim(), other.claim());
    assert_eq!(
        usize::from(a.unwrap().is_some()) + usize::from(b.unwrap().is_some()),
        1
    );
}
#[tokio::test]
async fn expired_claim_is_fenced_and_retried_with_new_generation() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    f.worker.submit(request(&f)).await.unwrap();
    let c = f.worker.claim().await.unwrap().unwrap();
    let id = c.id;
    let old = c.token;
    sqlx::query(
        "UPDATE memory_jobs SET lease_until=clock_timestamp()-interval '1 second' WHERE id=$1",
    )
    .bind(id)
    .execute(&f.pool)
    .await
    .unwrap();
    assert!(f.worker.execute(c).await.is_err());
    assert!(f.worker.claim().await.unwrap().is_none()); // expiry schedules backoff
    sqlx::query("UPDATE memory_jobs SET available_at=clock_timestamp() WHERE id=$1")
        .bind(id)
        .execute(&f.pool)
        .await
        .unwrap();
    let c = f.worker.claim().await.unwrap().unwrap();
    assert_ne!(old, c.token);
    assert_eq!(c.attempt, 2);
    f.worker.execute(c).await.unwrap();
    assert_eq!(
        f.worker.status(&f.scope, &f.fence, id).await.unwrap().state,
        "succeeded"
    );
}
struct Broken;
#[async_trait::async_trait]
impl Handler for Broken {
    async fn execute(&self, _: &Context, _: &Value) -> std::result::Result<Step, Failure> {
        Err(Failure::Transient)
    }
    async fn commit(
        &self,
        _: &mut Transaction<'static, Postgres>,
        _: &Reference,
        _: &Value,
    ) -> Result<()> {
        panic!("failed execution cannot commit")
    }
}
#[tokio::test]
async fn exhaustion_and_explicit_retry_preserve_identity() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let w = worker(f.pool.clone(), Arc::new(Broken));
    let r = w.submit(request(&f)).await.unwrap();
    sqlx::query("UPDATE memory_jobs SET max_attempts=2 WHERE id=$1")
        .bind(r.id)
        .execute(&f.pool)
        .await
        .unwrap();
    w.run_one().await.unwrap();
    assert!(w.claim().await.unwrap().is_none());
    sqlx::query("UPDATE memory_jobs SET available_at=clock_timestamp() WHERE id=$1")
        .bind(r.id)
        .execute(&f.pool)
        .await
        .unwrap();
    w.run_one().await.unwrap();
    let r = w.status(&f.scope, &f.fence, r.id).await.unwrap();
    assert_eq!(r.state, "failed");
    assert_eq!(r.reason.as_deref(), Some("retry_exhausted"));
    let r = w.retry(&f.scope, &f.fence, r.id, r.revision).await.unwrap();
    assert_eq!(r.attempts, 0);
    assert_eq!(r.state, "queued");
    f.worker.run_one().await.unwrap();
    assert_eq!(
        w.status(&f.scope, &f.fence, r.id).await.unwrap().state,
        "succeeded"
    );
}
pub(super) struct Checkpoint;
#[async_trait::async_trait]
impl Handler for Checkpoint {
    async fn execute(&self, c: &Context, _: &Value) -> std::result::Result<Step, Failure> {
        Ok(Step {
            done: c.checkpoint() == 1,
            result: serde_json::json!(c.checkpoint()),
        })
    }
    async fn commit(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        _: &Reference,
        r: &Value,
    ) -> Result<()> {
        sqlx::query("INSERT INTO worker_test_effects(step) VALUES($1)")
            .bind(r.as_i64().unwrap())
            .execute(&mut **tx)
            .await?;
        Ok(())
    }
}
#[tokio::test]
async fn committed_checkpoints_resume_without_duplicate_effects() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    sqlx::query("CREATE TABLE worker_test_effects(step bigint PRIMARY KEY)")
        .execute(&f.pool)
        .await
        .unwrap();
    let w = worker(f.pool.clone(), Arc::new(Checkpoint));
    let r = w.submit(request(&f)).await.unwrap();
    w.run_one().await.unwrap();
    let w = worker(f.pool.clone(), Arc::new(Checkpoint)); // process restart
    assert_eq!(
        w.status(&f.scope, &f.fence, r.id).await.unwrap().checkpoint,
        1
    );
    w.run_one().await.unwrap();
    assert_eq!(
        w.status(&f.scope, &f.fence, r.id).await.unwrap().state,
        "succeeded"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM worker_test_effects")
            .fetch_one(&f.pool)
            .await
            .unwrap(),
        2
    );
}
struct Rollback;
#[async_trait::async_trait]
impl Handler for Rollback {
    async fn execute(&self, _: &Context, _: &Value) -> std::result::Result<Step, Failure> {
        Ok(Step {
            done: true,
            result: Value::Null,
        })
    }
    async fn commit(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        _: &Reference,
        _: &Value,
    ) -> Result<()> {
        sqlx::query("INSERT INTO worker_test_effects(step) VALUES(1)")
            .execute(&mut **tx)
            .await?;
        Err(Error::Unavailable)
    }
}
#[tokio::test]
async fn crash_during_commit_rolls_back_effect_and_checkpoint() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    sqlx::query("CREATE TABLE worker_test_effects(step bigint PRIMARY KEY)")
        .execute(&f.pool)
        .await
        .unwrap();
    let w = worker(f.pool.clone(), Arc::new(Rollback));
    let r = w.submit(request(&f)).await.unwrap();
    assert!(w.run_one().await.is_err());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM worker_test_effects")
            .fetch_one(&f.pool)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        w.status(&f.scope, &f.fence, r.id).await.unwrap().checkpoint,
        0
    );
}
#[tokio::test]
async fn missing_handler_and_old_restored_payload_never_succeed() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let mut s = request(&f);
    s.kind = "memory.recall_replay".into();
    assert_eq!(f.worker.submit(s).await.unwrap_err(), Error::Unavailable);
    let r = f.worker.submit(request(&f)).await.unwrap();
    sqlx::query("UPDATE memory_jobs SET version=0 WHERE id=$1")
        .bind(r.id)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(!f.worker.run_one().await.unwrap());
    let r = f.worker.status(&f.scope, &f.fence, r.id).await.unwrap();
    assert_eq!(r.state, "failed");
    assert_eq!(r.reason.as_deref(), Some("version"));
}
#[tokio::test]
async fn older_worker_retains_unavailable_work_for_explicit_upgrade_retry() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let r = f.worker.submit(request(&f)).await.unwrap();
    let old = Worker::new(
        f.pool.clone(),
        AuthoritySelection::OwnedFixture,
        registry::Registry::default(),
    );
    assert!(!old.run_one().await.unwrap());
    let r = f.worker.status(&f.scope, &f.fence, r.id).await.unwrap();
    assert_eq!(r.state, "failed");
    assert_eq!(r.reason.as_deref(), Some("unavailable"));
    assert!(sqlx::query_scalar::<_, bool>(
        "SELECT payload IS NOT NULL FROM memory_jobs WHERE id=$1"
    )
    .bind(r.id)
    .fetch_one(&f.pool)
    .await
    .unwrap());
    f.worker
        .retry(&f.scope, &f.fence, r.id, r.revision)
        .await
        .unwrap();
    f.worker.run_one().await.unwrap();
    assert_eq!(
        f.worker
            .status(&f.scope, &f.fence, r.id)
            .await
            .unwrap()
            .state,
        "succeeded"
    );
}
#[tokio::test]
async fn unselected_authority_cannot_reap_or_invalidate_owned_work() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let r = f.worker.submit(request(&f)).await.unwrap();
    let disabled = Worker::new(
        f.pool.clone(),
        AuthoritySelection::Metrix,
        registry::Registry::default(),
    );
    assert!(matches!(disabled.claim().await, Err(Error::Unavailable)));
    assert_eq!(
        f.worker
            .status(&f.scope, &f.fence, r.id)
            .await
            .unwrap()
            .state,
        "queued"
    );
}

#[tokio::test]
async fn mem126_burst_at_capacity_preserves_refusals_and_recovers_without_limit_increase() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let limit: i32 =
        sqlx::query_scalar("SELECT max_pending FROM memory_job_limits WHERE singleton")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(limit, 256);
    // No worker drains during this controlled burst. Two existing jobs plus
    // 256 new submissions exceed capacity by exactly two, independent of load.
    for _ in 0..2 {
        f.worker.submit(request(&f)).await.unwrap();
    }
    let mut refused = Vec::new();
    for _ in 0..256 {
        let s = request(&f);
        if let Err(error) = f.worker.submit(s.clone()).await {
            assert_eq!(error, Error::Backpressure);
            refused.push(s);
        }
    }
    assert_eq!(refused.len(), 2);
    let skips: i64 = sqlx::query_scalar("SELECT skips FROM memory_job_admission_skips WHERE binding_id=$1 AND reason='backpressure'")
        .bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
    assert_eq!(skips, 2);
    // Free precisely two slots; retry the same keys only after capacity exists.
    for _ in 0..2 {
        assert!(f.worker.run_one().await.unwrap());
    }
    for s in refused {
        let receipt = f.worker.submit(s.clone()).await.unwrap();
        assert_eq!(f.worker.submit(s).await.unwrap().id, receipt.id);
    }
    let jobs: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_jobs WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(jobs, 258);
}

#[tokio::test]
async fn automatic_save_settlement_respects_worker_fixture_authority() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    for state in ["abandoned", "submitted"] {
        let f = fixture().await;
        let id = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO memory_write_candidates(id,tenant_id,binding_id,actor_id,credential_id,sensitivity,lineages,source_incarnations,payload) VALUES($1,$2,$3,$4,$5,'normal','{}','{}','{}')")
            .bind(&id).bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(f.scope.actor_id).bind(Uuid::new_v4()).execute(&f.pool).await.unwrap();
        sqlx::query("INSERT INTO memory_learning_queue(id,binding_id,kind,subject,reference,payload,state,expires_at) VALUES($1,$2,'memory.agent_write_judge',$3,$4,'{\"automatic_decision\":true}',$5,clock_timestamp()+interval '1 day')")
            .bind(Uuid::new_v4()).bind(f.scope.binding_id).bind(&id).bind(serde_json::to_value(request(&f).reference).unwrap()).bind(state).execute(&f.pool).await.unwrap();
        // Model the restored, non-fixture binding seen by an owned-fixture worker.
        sqlx::query("UPDATE memory_item_store_state SET fixture_only=false,policy_epochs[1]=policy_epochs[1]+1 WHERE binding_id=$1")
            .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
        let before: i64 = sqlx::query_scalar(
            "SELECT snapshot_revision FROM memory_item_store_state WHERE binding_id=$1",
        )
        .bind(f.scope.binding_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        assert_eq!(f.worker.dispatch_saves().await.unwrap(), 0);
        let row: (String, i64, i32, String) = sqlx::query_as("SELECT c.status,c.revision,q.attempts,q.state FROM memory_write_candidates c JOIN memory_learning_queue q ON q.subject=c.id WHERE c.id=$1")
            .bind(&id).fetch_one(&f.pool).await.unwrap();
        assert_eq!(row, ("pending".into(), 1, 0, state.into()));
        let reviews: i64 =
            sqlx::query_scalar("SELECT count(*) FROM memory_write_reviews WHERE candidate_id=$1")
                .bind(&id)
                .fetch_one(&f.pool)
                .await
                .unwrap();
        assert_eq!(reviews, 0);
        let after: i64 = sqlx::query_scalar(
            "SELECT snapshot_revision FROM memory_item_store_state WHERE binding_id=$1",
        )
        .bind(f.scope.binding_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        assert_eq!(before, after);
        // The same settlement still works for the worker's own authority.
        sqlx::query("UPDATE memory_item_store_state SET fixture_only=true,policy_epochs[1]=policy_epochs[1]+1 WHERE binding_id=$1")
            .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
        assert_eq!(f.worker.dispatch_saves().await.unwrap(), 1);
    }
}
/// EX-169: a worker that reports a failure after its lease ran out still
/// holds the claim until another worker reclaims the job. Its failure is
/// recorded; it is not dropped to leave the job `running` for the sweep.
#[tokio::test]
async fn failure_after_lease_expiry_is_recorded_for_an_unreclaimed_claim() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let r = f.worker.submit(request(&f)).await.unwrap();
    let c = f.worker.claim().await.unwrap().unwrap();
    expire_lease(&f.pool, r.id).await;
    f.worker.fail(&c, Failure::Uncertain).await.unwrap();
    let late = f.worker.status(&f.scope, &f.fence, r.id).await.unwrap();
    assert_eq!(late.state, "failed");
    assert_eq!(late.reason.as_deref(), Some("outcome_unknown"));
    // The uncertain outcome is terminal: the sweep does not requeue it.
    assert!(f.worker.claim().await.unwrap().is_none());
    assert_eq!(
        f.worker.status(&f.scope, &f.fence, r.id).await.unwrap(),
        late
    );
}
/// EX-169: once the sweep returned an expired job and another worker claimed
/// it, the first worker's late failure changes nothing.
#[tokio::test]
async fn failure_after_lease_expiry_never_touches_a_reclaimed_job() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let r = f.worker.submit(request(&f)).await.unwrap();
    let old = f.worker.claim().await.unwrap().unwrap();
    expire_lease(&f.pool, r.id).await;
    assert!(f.worker.claim().await.unwrap().is_none()); // expiry schedules backoff
    let swept = f.worker.status(&f.scope, &f.fence, r.id).await.unwrap();
    assert_eq!(swept.state, "queued");
    f.worker.fail(&old, Failure::Uncertain).await.unwrap();
    assert_eq!(
        f.worker.status(&f.scope, &f.fence, r.id).await.unwrap(),
        swept
    );
    sqlx::query("UPDATE memory_jobs SET available_at=clock_timestamp() WHERE id=$1")
        .bind(r.id)
        .execute(&f.pool)
        .await
        .unwrap();
    let new = f.worker.claim().await.unwrap().unwrap();
    assert_ne!(old.token, new.token);
    let running = f.worker.status(&f.scope, &f.fence, r.id).await.unwrap();
    for failure in [Failure::Uncertain, Failure::Busy, Failure::Quota] {
        f.worker.fail(&old, failure).await.unwrap();
    }
    assert_eq!(
        f.worker.status(&f.scope, &f.fence, r.id).await.unwrap(),
        running
    );
    f.worker.execute(new).await.unwrap();
    assert_eq!(
        f.worker
            .status(&f.scope, &f.fence, r.id)
            .await
            .unwrap()
            .state,
        "succeeded"
    );
}
async fn expire_lease(pool: &PgPool, id: Uuid) {
    sqlx::query(
        "UPDATE memory_jobs SET lease_until=clock_timestamp()-interval '1 second' WHERE id=$1",
    )
    .bind(id)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn health_sweep_clears_idle_alarms_without_grants_or_replay() {
    use crate::memory::{health::Health, quality::Quality, service::alarms_due_at};
    let f = fixture().await;
    let binding = f.scope.binding_id;
    sqlx::query("UPDATE memory_usefulness_grading SET enabled=false")
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO memory_quality_alarms(binding_id,code,active)
         SELECT $1,code,true FROM unnest(ARRAY['background_model_stalled','judge_latency_over_one_hour',
         'usefulness_judge_stalled','promotion_audit_low_precision','capture_save_needs_review',
         'retrieval_partial','retrieval_low_precision','recall_failure_rate_high']) code").bind(binding).execute(&f.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO memory_quality_runs(id,binding_id,kind,day,state,report)
      VALUES(gen_random_uuid(),$1,'live_v1',current_date,'partial','{\"status\":\"partial\"}')",
    )
    .bind(binding)
    .execute(&f.pool)
    .await
    .unwrap();
    let quality = Quality::new(f.store.clone())
        .alarms(&f.scope, &f.fence)
        .await
        .unwrap();
    assert_eq!(quality["usefulness_judge"], "disabled");
    let health = Health::new(f.store.clone())
        .health(&f.scope, &f.fence, true)
        .await
        .unwrap();
    assert_eq!(
        health["components"]["quality"]["usefulness_judge"],
        "disabled"
    );
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=now()")
        .execute(&f.pool)
        .await
        .unwrap();
    let now = time::OffsetDateTime::now_utc();
    assert_eq!(alarms_due_at(f.store.context(), now).await.unwrap(), 1);
    // Backlog rules and a newer replay clear. Windowed evidence (a recall
    // failure rate, an audit) has no traffic to read without a grant and stays.
    let held = [
        "promotion_audit_low_precision",
        "recall_failure_rate_high",
        "retrieval_partial",
    ];
    let active = || async {
        sqlx::query_scalar::<_, String>(
            "SELECT code FROM memory_quality_alarms WHERE active ORDER BY code",
        )
        .fetch_all(&f.pool)
        .await
        .unwrap()
    };
    assert_eq!(active().await, held);
    // A replay that stopped running is not a clean replay.
    alarms_due_at(f.store.context(), now + time::Duration::days(31))
        .await
        .unwrap();
    assert_eq!(active().await, held);
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_quality_runs")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(runs, 1);
}

#[tokio::test]
async fn health_sweep_expires_all_kinds_and_reports_missed_captures() {
    let f = fixture().await;
    sqlx::query(
        "INSERT INTO memory_learning_queue(id,binding_id,kind,subject,reference,expires_at)
        SELECT gen_random_uuid(),$1,kind,kind,$2,now()-interval '31 days'
        FROM unnest(ARRAY['memory.consolidate','memory.entities','memory.agent_write_judge']) kind",
    )
    .bind(f.scope.binding_id)
    .bind(serde_json::json!(request(&f).reference))
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO memory_learning_queue(id,binding_id,kind,subject,reference,expires_at)
      VALUES(gen_random_uuid(),$1,'memory.entities','fresh','{}',now()+interval '1 day')",
    )
    .bind(f.scope.binding_id)
    .execute(&f.pool)
    .await
    .unwrap();
    for _ in 0..2 {
        f.worker.dispatch_background().await.unwrap();
        let health = crate::memory::health::Health::new(f.store.clone())
            .health(&f.scope, &f.fence, true)
            .await
            .unwrap();
        let pipeline = &health["components"]["pipeline"];
        assert_eq!(pipeline["learning_waiting"], 1);
        assert_eq!(pipeline["learning_expired"], 3);
        // No capture handoff stands behind this reference, so nothing is lost.
        assert_eq!(pipeline["expired_captures_unsaved"], 0);
    }
}

#[tokio::test]
async fn an_idle_worker_cleans_up_once_a_minute_and_again_after_a_failure() {
    let f = fixture().await;
    let job = f.worker.submit(request(&f)).await.unwrap().id;
    let expire = || async {
        sqlx::query("UPDATE memory_job_events SET created_at=now()-interval '31 days'")
            .execute(&f.pool)
            .await
            .unwrap();
    };
    let events = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM memory_job_events WHERE job_id=$1")
            .bind(job)
            .fetch_one(&f.pool)
            .await
            .unwrap()
    };
    // Nothing to claim, so every check below is an idle one.
    sqlx::query("UPDATE memory_jobs SET available_at=now()+interval '1 day'")
        .execute(&f.pool)
        .await
        .unwrap();
    expire().await;
    assert!(events().await > 0);
    assert!(f.worker.claim().await.unwrap().is_none());
    assert_eq!(events().await, 0);
    sqlx::query(
        "INSERT INTO memory_job_events(job_id,revision,state,checkpoint) VALUES($1,99,'queued',0)",
    )
    .bind(job)
    .execute(&f.pool)
    .await
    .unwrap();
    expire().await;
    // The next checks, also by a clone, leave the table alone until it is due.
    assert!(f.worker.clone().claim().await.unwrap().is_none());
    assert_eq!(events().await, 1);
    *f.worker.swept.lock().unwrap() = None;
    // A cleanup that failed is due again at the next check.
    sqlx::query("ALTER TABLE memory_job_events RENAME TO hidden_job_events")
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(f.worker.claim().await.is_err());
    sqlx::query("ALTER TABLE hidden_job_events RENAME TO memory_job_events")
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(f.worker.claim().await.unwrap().is_none());
    assert_eq!(events().await, 0);
}
