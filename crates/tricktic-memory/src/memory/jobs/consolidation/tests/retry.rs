//! EX-19: a failed judge call is no verdict. The proposal stays pending and
//! the judge runs again later; earlier judge_failed rejections are reopened.
use super::*;
use crate::memory::candidates::settle;
use memory_protocol::memory::{Dispatch, ADAPTER_VERSION};

async fn relay(f: &Fixture, content: &str) -> String {
    let body = json!({"scope":{"type":"project","id":"fixture-project"},"content":content,"title":content.split(':').next().unwrap(),"kind":"note","authored_by":"agent","auto_promote":false,"sources":[{"type":"agent_note","id":"fixture","evidence_note":"Relayed by the fixture."}]});
    let r = f
        .store
        .dispatch_writes(Dispatch {
            contract_version: ADAPTER_VERSION.into(),
            request_id: Uuid::new_v4(),
            scope: f.scope.clone(),
            fence: f.fence.clone(),
            method: "POST".into(),
            path: "/api/v1/memory/candidates".into(),
            query: None,
            body,
            idempotency_key: Some(Uuid::new_v4().to_string()),
            expected_revision: None,
            stream_cursor: None,
        })
        .await
        .unwrap();
    r.body["candidate"]["id"].as_str().unwrap().to_string()
}
/// One worker pass over due judge work, then its jobs.
async fn pass(f: &Fixture) {
    sqlx::query("UPDATE memory_learning_queue SET available_at=clock_timestamp()")
        .execute(&f.pool)
        .await
        .unwrap();
    f.worker.dispatch_learning().await.unwrap();
    f.drain().await;
}
async fn status(f: &Fixture, id: &str) -> (String, i64) {
    sqlx::query_as("SELECT status,revision FROM memory_write_candidates WHERE id=$1")
        .bind(id)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}
async fn queue(f: &Fixture, id: &str) -> (String, i32, bool, Value) {
    sqlx::query_as("SELECT state,attempts,available_at>clock_timestamp()+interval '90 seconds',reference FROM memory_learning_queue WHERE subject=$1")
        .bind(id)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}
async fn jobs(f: &Fixture) -> Vec<(String, Option<String>, bool)> {
    sqlx::query_as("SELECT state,reason,payload IS NOT NULL FROM memory_jobs WHERE kind='memory.agent_write_judge' ORDER BY created_at,id")
        .fetch_all(&f.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn failed_judge_call_keeps_the_proposal_pending_and_retries_with_backoff() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let _clock = crate::memory::retrieval::timing::test_clock::pause().await;
    f.fake.behavior.store(4, Ordering::SeqCst);
    let c = relay(
        &f,
        "Retry port: the synthetic retry service listens on 8123.",
    )
    .await;
    pass(&f).await;
    // Settling the failed job requeues it instead of rejecting.
    let before_settlement: time::OffsetDateTime = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    f.worker.dispatch_learning().await.unwrap();
    assert_eq!(status(&f, &c).await.0, "pending");
    // Compare the stored schedule with settlement's lower bound, not with the
    // time this assertion happens to run on a busy host.
    let (state, attempts, later): (String, i32, bool) = sqlx::query_as(
        "SELECT state,attempts,available_at >= $2 + interval '120 seconds' FROM memory_learning_queue WHERE subject=$1",
    )
    .bind(&c)
    .bind(before_settlement)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!((state.as_str(), attempts, later), ("pending", 1, true));
    // A specific failure, and the superseded job no longer holds a queue slot.
    assert_eq!(
        jobs(&f).await,
        vec![("failed".into(), Some("invalid_output".into()), false)]
    );
    let failure: Value =
        sqlx::query_scalar("SELECT failure FROM memory_provider_usage WHERE failure IS NOT NULL")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(
        failure,
        json!({"class":"invalid_output","subtype":"error_max_structured_output_retries",
            "terminal_reason":"structured_output_retry_exhausted","api_error":null,
            "api_status":null,"check":null})
    );
    let reviews: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_write_reviews WHERE candidate_id=$1")
            .bind(&c)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(reviews, 0);

    // Not yet due: nothing is dispatched before the backoff ends.
    // Explicit eligibility control keeps this check valid even if the host is
    // descheduled beyond the retry interval. pass() makes it due afterwards.
    sqlx::query("UPDATE memory_learning_queue SET available_at='infinity' WHERE subject=$1")
        .bind(&c)
        .execute(&f.pool)
        .await
        .unwrap();
    f.worker.dispatch_learning().await.unwrap();
    assert_eq!(jobs(&f).await.len(), 1);

    // The retry is a new job and decides the proposal.
    f.fake.behavior.store(0, Ordering::SeqCst);
    pass(&f).await;
    assert_eq!(status(&f, &c).await.0, "promoted");
    let all = jobs(&f).await;
    assert_eq!(all.len(), 2);
    assert_eq!(all[1].0, "succeeded");
    tokio::time::resume();
}

#[tokio::test]
async fn mem159_untyped_api_failure_preserves_diagnostics_save_age_and_history() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    f.fake.behavior.store(8, Ordering::SeqCst);
    let c = relay(
        &f,
        "Synthetic save: preserve this candidate while diagnosing the provider.",
    )
    .await;
    sqlx::query("UPDATE memory_learning_queue SET created_at=clock_timestamp()-interval '2 days' WHERE subject=$1")
        .bind(&c).execute(&f.pool).await.unwrap();
    let before: (Value, String) = sqlx::query_as("SELECT c.payload,q.created_at::text FROM memory_write_candidates c JOIN memory_learning_queue q ON q.subject=c.id WHERE c.id=$1")
        .bind(&c).fetch_one(&f.pool).await.unwrap();
    pass(&f).await;
    f.worker.dispatch_learning().await.unwrap();
    let failure: Value =
        sqlx::query_scalar("SELECT failure FROM memory_provider_usage WHERE failure IS NOT NULL")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(
        failure,
        json!({"class":"unknown","subtype":"success","terminal_reason":"api_error",
        "api_error":null,"api_status":null,"check":"cli_content_filter"})
    );
    assert_eq!(
        jobs(&f).await,
        vec![("failed".into(), Some("outcome_unknown".into()), false)]
    );
    assert_eq!(status(&f, &c).await, ("pending".into(), 1));
    let (state, attempts, later, _) = queue(&f, &c).await;
    assert_eq!((state.as_str(), attempts, later), ("pending", 1, true));
    let after: (Value, String) = sqlx::query_as("SELECT c.payload,q.created_at::text FROM memory_write_candidates c JOIN memory_learning_queue q ON q.subject=c.id WHERE c.id=$1")
        .bind(&c).fetch_one(&f.pool).await.unwrap();
    assert_eq!(before, after);
    let reviews: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_write_reviews WHERE candidate_id=$1")
            .bind(&c)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(reviews, 0);
    let overdue: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_waiting_saves WHERE created_at<clock_timestamp()-interval '300 seconds'")
        .fetch_one(&f.pool).await.unwrap();
    assert_eq!(overdue, 1);
    // Diagnostics cannot turn failed provider output into an accepted judgment.
    // A later successful normal attempt is still needed to decide the save.
    f.fake.behavior.store(0, Ordering::SeqCst);
    pass(&f).await;
    assert_eq!(status(&f, &c).await.0, "promoted");
    assert_eq!(jobs(&f).await.len(), 2);
    let waiting: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_waiting_saves")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(waiting, 0);
}

#[tokio::test]
async fn mem159_owner_set_aside_preserves_save_and_history_and_restore_is_promotion() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    f.fake.behavior.store(8, Ordering::SeqCst);
    let id = relay(
        &f,
        "Synthetic disposition: retain this proposal and its failed judgment.",
    )
    .await;
    pass(&f).await;
    f.worker.dispatch_learning().await.unwrap();
    let before: (Value, String, i32, Uuid) = sqlx::query_as("SELECT c.payload,q.created_at::text,q.attempts,q.id FROM memory_write_candidates c JOIN memory_learning_queue q ON q.subject=c.id WHERE c.id=$1")
        .bind(&id).fetch_one(&f.pool).await.unwrap();
    let review = |action: &str, expected_revision| crate::memory::candidates::Review {
        expected_revision,
        action: action.into(),
        merge_target: None,
        applicability: None,
        applicability_confirmation: None,
    };
    let result = f
        .store
        .review_candidate(
            &f.scope,
            &f.fence,
            &id,
            "mem159-set-aside",
            review("reject", 1),
        )
        .await
        .unwrap();
    assert_eq!(result["status"], "rejected");
    assert_eq!(status(&f, &id).await, ("rejected".into(), 2));
    // Replaying the same owner request cannot add a second review.
    f.store
        .review_candidate(
            &f.scope,
            &f.fence,
            &id,
            "mem159-set-aside",
            review("reject", 1),
        )
        .await
        .unwrap();
    let after: (Value, String, i32, Uuid) = sqlx::query_as("SELECT c.payload,q.created_at::text,q.attempts,q.id FROM memory_write_candidates c JOIN memory_learning_queue q ON q.subject=c.id WHERE c.id=$1")
        .bind(&id).fetch_one(&f.pool).await.unwrap();
    assert_eq!(before, after);
    assert_eq!(
        jobs(&f).await,
        vec![("failed".into(), Some("outcome_unknown".into()), false)]
    );
    let (waiting,reviews,usage):(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM memory_waiting_saves),(SELECT count(*) FROM memory_write_reviews WHERE candidate_id=$1),(SELECT count(*) FROM memory_provider_usage WHERE failure->>'check'='cli_content_filter')")
        .bind(&id).fetch_one(&f.pool).await.unwrap();
    assert_eq!((waiting, reviews, usage), (0, 1, 1));
    f.store
        .review_candidate(
            &f.scope,
            &f.fence,
            &id,
            "mem159-restore",
            review("promote", 2),
        )
        .await
        .unwrap();
    assert_eq!(status(&f, &id).await, ("promoted".into(), 3));
    let actions: Vec<String> = sqlx::query_scalar(
        "SELECT action FROM memory_write_reviews WHERE candidate_id=$1 ORDER BY created_at,id",
    )
    .bind(&id)
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(actions, vec!["rejected", "promoted"]);
    let retained: Value =
        sqlx::query_scalar("SELECT payload FROM memory_write_candidates WHERE id=$1")
            .bind(&id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(before.0, retained);
}

#[tokio::test]
async fn migration_reopens_judge_failed_rejections_and_queues_the_judge_again() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    f.fake.behavior.store(4, Ordering::SeqCst);
    let failed = relay(
        &f,
        "Reopen port: the synthetic reopen service listens on 8124.",
    )
    .await;
    let decided = relay(
        &f,
        "Kept rejection: the owner rejected this one afterwards.",
    )
    .await;
    pass(&f).await;
    // What EX-14 settling did before this release: reject as judge_failed.
    for (id, reason) in [(&failed, "judge_failed"), (&decided, "judge_failed")] {
        sqlx::query(
            "UPDATE memory_write_candidates SET status='rejected',revision=revision+1 WHERE id=$1",
        )
        .bind(id)
        .execute(&f.pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO memory_write_reviews(id,candidate_id,actor_id,action,payload) VALUES($1,$2,$3,'rejected',$4)")
            .bind(Uuid::new_v4()).bind(id).bind(f.scope.actor_id).bind(settle::rejection(reason)).execute(&f.pool).await.unwrap();
    }
    // A later owner decision on `decided` is kept.
    sqlx::query("INSERT INTO memory_write_reviews(id,candidate_id,actor_id,action,payload,created_at) VALUES($1,$2,$3,'rejected',$4,clock_timestamp()+interval '1 second')")
        .bind(Uuid::new_v4()).bind(&decided).bind(f.scope.actor_id).bind(json!({"owner_reviewer":"fixture"})).execute(&f.pool).await.unwrap();
    let before = status(&f, &failed).await.1;

    let sql = include_str!("../../../../../../../migrations/20261016010000_memory_judge_retry.sql");
    let reopen = &sql[sql.find("WITH settled").unwrap()..];
    sqlx::query(reopen).execute(&f.pool).await.unwrap();
    sqlx::query(reopen).execute(&f.pool).await.unwrap(); // idempotent

    assert_eq!(status(&f, &failed).await, ("pending".into(), before + 1));
    assert_eq!(status(&f, &decided).await.0, "rejected");
    let (state, attempts, _, reference) = queue(&f, &failed).await;
    assert_eq!((state.as_str(), attempts), ("pending", 1));
    assert_eq!(reference["sources"][0]["revision"], json!(before + 1));
    let action: String = sqlx::query_scalar("SELECT action FROM memory_write_reviews WHERE candidate_id=$1 ORDER BY created_at DESC,id DESC LIMIT 1")
        .bind(&failed).fetch_one(&f.pool).await.unwrap();
    assert_eq!(action, "reopened");
    // Only the reopened proposal's failed job released its queue slot.
    let held = jobs(&f)
        .await
        .iter()
        .filter(|(_, _, payload)| *payload)
        .count();
    assert_eq!(held, 1);

    f.fake.behavior.store(0, Ordering::SeqCst);
    pass(&f).await;
    assert_eq!(status(&f, &failed).await.0, "promoted");
    assert_eq!(status(&f, &decided).await.0, "rejected");
}

#[tokio::test]
async fn background_quota_does_not_reject_or_resubmit_an_agent_write() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    f.fake.behavior.store(5, Ordering::SeqCst);
    let id = relay(
        &f,
        "Quota recovery port: use port 8123 for the synthetic service.",
    )
    .await;
    pass(&f).await;
    f.worker.dispatch_learning().await.unwrap();
    assert_eq!(status(&f, &id).await.0, "pending");
    assert_eq!(
        jobs(&f).await,
        vec![("queued".into(), Some("quota".into()), true)]
    );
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
    pass(&f).await;
    assert_eq!(jobs(&f).await.len(), 1);
    assert_eq!(jobs(&f).await[0].0, "succeeded");
    assert_eq!(status(&f, &id).await.0, "promoted");
}

async fn capture_needs_review(f: &Fixture) -> bool {
    let quality = crate::memory::quality::Quality::new(f.store.clone());
    let report = quality.alarms(&f.scope, &f.fence).await.unwrap();
    report["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|alarm| alarm["code"] == "capture_save_needs_review")
        .unwrap()["active"]
        .as_bool()
        .unwrap()
}

#[tokio::test]
async fn capture_save_retries_unavailable_provider_at_same_checkpoint() {
    if skip() {
        return;
    }
    let mut f = Fixture::new().await;
    f.reference = f.capture().await.0;
    let job = f.submit(Options::default()).await;
    f.fake.behavior.store(9, Ordering::SeqCst);
    f.drain().await;
    assert_eq!(
        f.state(job).await,
        ("queued".into(), Some("unavailable".into()))
    );
    assert!(!capture_needs_review(&f).await);
    let failed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_provider_usage WHERE job_id=$1 AND state='failed' AND failure->>'class'='unavailable'",
    )
    .bind(job)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(failed, 1);
    sqlx::query("UPDATE memory_jobs SET available_at=clock_timestamp() WHERE id=$1")
        .bind(job)
        .execute(&f.pool)
        .await
        .unwrap();
    f.fake.behavior.store(0, Ordering::SeqCst);
    f.drain().await;
    assert_eq!(f.state(job).await.0, "succeeded");
    assert_eq!(f.count("memory_write_candidates").await, 1);
}

#[tokio::test]
async fn capture_save_reports_terminal_failure_until_that_part_succeeds() {
    if skip() {
        return;
    }
    for (behavior, reason) in [
        (8, "outcome_unknown"),
        (9, "unavailable"),
        (4, "invalid_output"),
    ] {
        let mut f = Fixture::new().await;
        let part = f.capture().await.0;
        f.reference = part.clone();
        let failed = f.submit(Options::default()).await;
        sqlx::query("UPDATE memory_jobs SET max_attempts=1 WHERE id=$1")
            .bind(failed)
            .execute(&f.pool)
            .await
            .unwrap();
        f.fake.behavior.store(behavior, Ordering::SeqCst);
        f.drain().await;
        assert_eq!(
            f.state(failed).await,
            ("failed".into(), Some(reason.into()))
        );
        assert_eq!(f.fake.calls.load(Ordering::SeqCst), 1);
        assert!(capture_needs_review(&f).await);
        let quality = crate::memory::quality::Quality::new(f.store.clone());
        quality
            .refresh_alarms(&f.scope, &f.fence, time::OffsetDateTime::now_utc())
            .await
            .unwrap();
        let health = crate::memory::health::Health::new(f.store.clone());
        let status = health.health(&f.scope, &f.fence, true).await.unwrap();
        assert!(status["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason["message"]
                .as_str()
                .is_some_and(|message| message.contains("session part still needs saving"))));
        f.fake.behavior.store(0, Ordering::SeqCst);
        f.reference = f.capture().await.0;
        let other = f.submit(Options::default()).await;
        f.drain().await;
        assert_eq!(f.state(other).await.0, "succeeded");
        assert!(capture_needs_review(&f).await);
        f.reference = part;
        let recovered = f.submit(Options::default()).await;
        f.drain().await;
        assert_eq!(f.state(recovered).await.0, "succeeded");
        assert!(!capture_needs_review(&f).await);
    }
}

/// EX-228: a session part whose model call has no usable receipt is retried
/// with a new call, not failed for good. Both the provider's own "unknown"
/// report and a call cut off in flight (receipt left `dispatched`) recover.
#[tokio::test]
async fn capture_save_retries_a_call_without_a_usable_receipt() {
    if skip() {
        return;
    }
    let mut f = Fixture::new().await;
    f.reference = f.capture().await.0;
    let job = f.submit(Options::default()).await;
    let pool = f.pool.clone();
    let due = || {
        sqlx::query("UPDATE memory_jobs SET available_at=clock_timestamp() WHERE id=$1")
            .bind(job)
            .execute(&pool)
    };
    // The provider reports an unknown outcome: the job waits for a retry.
    f.fake.behavior.store(8, Ordering::SeqCst);
    f.drain().await;
    assert_eq!(
        f.state(job).await,
        ("queued".into(), Some("outcome_unknown".into()))
    );
    assert!(!capture_needs_review(&f).await);
    let effect = || {
        sqlx::query_scalar::<_, Uuid>(
            "SELECT effect_id FROM memory_job_effects WHERE job_id=$1 AND checkpoint=0",
        )
        .bind(job)
        .fetch_one(&pool)
    };
    let first: Uuid = sqlx::query_scalar(
        "SELECT id FROM memory_provider_usage WHERE job_id=$1 AND state='failed'",
    )
    .bind(job)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_ne!(effect().await.unwrap(), first);
    // A call cut off in flight: its receipt stays dispatched and the next
    // attempt finds it. That attempt closes it and retries with a new call.
    sqlx::query("UPDATE memory_job_effects SET effect_id=$2 WHERE job_id=$1 AND checkpoint=0")
        .bind(job)
        .bind(first)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_provider_usage SET state='dispatched',failure=NULL,finished_at=NULL WHERE id=$1")
        .bind(first)
        .execute(&f.pool)
        .await
        .unwrap();
    f.fake.behavior.store(0, Ordering::SeqCst);
    let calls = f.fake.calls.load(Ordering::SeqCst);
    due().await.unwrap();
    f.drain().await;
    assert_eq!(
        f.state(job).await,
        ("queued".into(), Some("outcome_unknown".into()))
    );
    // Finding the unacknowledged receipt sends nothing.
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls);
    let closed: (String, Value) =
        sqlx::query_as("SELECT state,failure FROM memory_provider_usage WHERE id=$1")
            .bind(first)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(
        closed,
        (
            "failed".into(),
            json!({"class":"interrupted","subtype":"retried"})
        )
    );
    assert_ne!(effect().await.unwrap(), first);
    due().await.unwrap();
    f.drain().await;
    assert_eq!(f.state(job).await.0, "succeeded");
    assert_eq!(f.count("memory_write_candidates").await, 1);
    assert!(!capture_needs_review(&f).await);
}

/// EX-228: while a Writer call runs, a storage error in the checks that it
/// is still allowed does not end the call. One failed check used to end it,
/// and its retry then failed for good with an unknown outcome.
#[tokio::test]
async fn a_storage_error_during_a_model_call_does_not_end_the_call() {
    if skip() {
        return;
    }
    let mut f = Fixture::new().await;
    f.reference = f.capture().await.0;
    let job = f.submit(Options::default()).await;
    f.fake.behavior.store(2, Ordering::SeqCst);
    let control = async {
        f.fake.started.notified().await;
        // Both the job's and the provider's checks read the grant. Without
        // the privilege every check fails with a storage error.
        let failed = || {
            sqlx::query_scalar::<_, i64>(
                "SELECT xact_rollback FROM pg_stat_database WHERE datname=current_database()",
            )
            .fetch_one(&f.pool)
        };
        let before = failed().await.unwrap();
        sqlx::query("REVOKE ALL ON memory_facade_grants FROM CURRENT_USER")
            .execute(&f.pool)
            .await
            .unwrap();
        // Wait for failed checks (a condition, not a fixed time).
        for _ in 0..600 {
            if failed().await.unwrap() >= before + 5 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(failed().await.unwrap() >= before + 5, "no check failed");
        sqlx::query("GRANT ALL ON memory_facade_grants TO CURRENT_USER")
            .execute(&f.pool)
            .await
            .unwrap();
        f.fake.behavior.store(0, Ordering::SeqCst);
        f.fake.release.notify_one();
    };
    let (ran, ()) = tokio::join!(f.worker.run_one(), control);
    assert!(ran.unwrap());
    // The Writer step finished with the one call it sent.
    assert_eq!(f.state(job).await, ("queued".into(), None));
    let usage: Vec<(String, Option<Value>)> = sqlx::query_as(
        "SELECT state,failure FROM memory_provider_usage WHERE job_id=$1 ORDER BY created_at",
    )
    .bind(job)
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(usage, vec![("succeeded".into(), None)]);
    f.drain().await;
    assert_eq!(f.state(job).await.0, "succeeded");
}

#[test]
fn a_storage_timeout_inside_a_save_step_is_retried() {
    use crate::memory::jobs::{registry::Failure, Error};
    for e in [Error::Transient, Error::Lease] {
        assert!(matches!(super::super::failure(e), Failure::Transient));
    }
    assert!(matches!(
        super::super::failure(Error::Unavailable),
        Failure::Unavailable
    ));
    assert!(matches!(
        super::super::failure(Error::Invalid),
        Failure::Permanent
    ));
}

/// EX-228: an answer that fails the reply check is retried with a new call
/// identity within the job's attempts; its failed receipt is not replayed.
#[tokio::test]
async fn capture_save_retries_an_answer_that_failed_the_reply_check() {
    if skip() {
        return;
    }
    let mut f = Fixture::new().await;
    f.reference = f.capture().await.0;
    let job = f.submit(Options::default()).await;
    f.fake.behavior.store(4, Ordering::SeqCst);
    f.drain().await;
    assert_eq!(
        f.state(job).await,
        ("queued".into(), Some("invalid_output".into()))
    );
    let failed: Uuid = sqlx::query_scalar(
        "SELECT id FROM memory_provider_usage WHERE job_id=$1 AND state='failed'",
    )
    .bind(job)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    let effect: Uuid = sqlx::query_scalar(
        "SELECT effect_id FROM memory_job_effects WHERE job_id=$1 AND checkpoint=0",
    )
    .bind(job)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_ne!(effect, failed);
    f.fake.behavior.store(0, Ordering::SeqCst);
    let calls = f.fake.calls.load(Ordering::SeqCst);
    sqlx::query("UPDATE memory_jobs SET available_at=clock_timestamp() WHERE id=$1")
        .bind(job)
        .execute(&f.pool)
        .await
        .unwrap();
    f.drain().await;
    assert_eq!(f.state(job).await.0, "succeeded");
    assert!(f.fake.calls.load(Ordering::SeqCst) > calls);
    assert!(!capture_needs_review(&f).await);
}
