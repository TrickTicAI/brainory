use super::*;
use crate::memory::{
    jobs::registry::{Failure, Registry},
    ports::Permit,
    quality::Quality,
};
use std::sync::atomic::AtomicUsize;

fn promoted(f: &Fixture) -> Record {
    let mut r = f.record.clone();
    r.pinned = false;
    r.read_only = false;
    r.trust_tier = "derived_trusted".into();
    r.source_authority = "agent".into();
    r.created_by_actor_type = "agent".into();
    r.created_at = formatted(OffsetDateTime::now_utc() - time::Duration::days(2));
    r
}
async fn configure(f: &Fixture, enabled: bool) {
    Quality::new(f.store.clone())
        .configure(&f.scope, &f.fence, enabled, 86400)
        .await
        .unwrap();
}
async fn persisted(f: &Fixture, now: OffsetDateTime) -> (bool, bool) {
    Quality::new(f.store.clone())
        .refresh_alarms(&f.scope, &f.fence, now)
        .await
        .unwrap();
    let flags: Vec<bool> = sqlx::query_scalar("SELECT active FROM memory_quality_alarms WHERE code IN ('promotion_audit_unavailable','promotion_audit_low_precision') ORDER BY code")
        .fetch_all(&f.pool).await.unwrap();
    (flags[1], flags[0])
}
async fn displayed(f: &Fixture) -> (bool, bool) {
    let values = Quality::new(f.store.clone())
        .alarms(&f.scope, &f.fence)
        .await
        .unwrap();
    let active = |code| {
        values["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["code"] == code)
            .unwrap()["active"]
            .as_bool()
            .unwrap()
    };
    (
        active("promotion_audit_unavailable"),
        active("promotion_audit_low_precision"),
    )
}
struct AuditModel(AtomicUsize);
#[async_trait::async_trait]
impl Model for AuditModel {
    fn cloud(&self) -> bool {
        false
    }
    async fn call(
        &self,
        _: &Permit<'_>,
        _: &str,
        input: &Value,
    ) -> std::result::Result<Value, Failure> {
        let mode = self.0.load(Ordering::SeqCst);
        if mode == 2 {
            return Err(Failure::InvalidOutput);
        }
        let values: Vec<_> = input["evidence"]["candidates"].as_array().unwrap().iter().enumerate().map(|(i,v)| {
            let approved = mode == 1 || (mode == 3 && i < 9);
            json!({"id":v["id"],"approved":approved,"score":if approved{0.95}else{0.1},"reason":"Synthetic audit judgment"})
        }).collect();
        Ok(
            json!({"origin":"model","judged":true,"model":{"provider":"fixture","model":"auditor","revision":"1"},"producer":{"provider":"fixture","model":"writer","revision":"1"},"output":{"results":values}}),
        )
    }
}
fn auditor(f: &Fixture) -> (jobs::Worker, Arc<AuditModel>) {
    let model = Arc::new(AuditModel(AtomicUsize::new(0)));
    let mut registry = Registry::default();
    jobs::processing::register(&mut registry);
    Quality::new(f.store.clone())
        .register_auditor(&mut registry, model.clone())
        .unwrap();
    (
        jobs::Worker::new(
            f.pool.clone(),
            crate::memory::store::items::AuthoritySelection::OwnedFixture,
            registry,
        ),
        model,
    )
}
async fn audit(f: &Fixture, worker: &jobs::Worker, sources: Vec<SourceRef>) -> Uuid {
    let mut reference = f.reference.clone();
    reference.sources = sources;
    let receipt = worker
        .submit(memory_protocol::memory::jobs::Submission {
            version: 1,
            kind: "memory.auto_promotion_audit".into(),
            reference,
            payload: Value::Null,
            idempotency_key: Uuid::new_v4(),
        })
        .await
        .unwrap();
    assert!(worker.run_one().await.unwrap());
    receipt.id
}

#[tokio::test]
async fn promotion_audit_alarms_require_schedule_learning_and_eligible_data() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let now = OffsetDateTime::now_utc();
    // Owner-protected seed has a candidate id but is not audit eligible.
    configure(&f, true).await;
    assert_eq!(persisted(&f, now).await, (false, false));
    for kind in 0..6 {
        let mut r = promoted(&f);
        match kind {
            0 => r.pinned = true,
            1 => r.read_only = true,
            2 => r.trust_tier = "owner".into(),
            3 => {
                r.created_by_actor_type = "user".into();
                r.source_authority = "owner".into();
            }
            4 => r.originating_candidate_id = None,
            _ => r.status = "archived".into(),
        }
        f.add(r).await;
    }
    assert_eq!(persisted(&f, now).await, (false, false));
    // Missing source evidence cannot consume dispatch slots or raise an alarm.
    let mut sourceless = promoted(&f);
    sourceless.id = format!("mem_{}", Uuid::new_v4());
    sourceless.lineage_id = Uuid::new_v4();
    sourceless.aliases.clear();
    f.store
        .import_fixture(
            &f.scope,
            &f.fence,
            crate::memory::store::items::fixture::FixturePage {
                schema: domain::FIXTURE_SCHEMA.into(),
                source_revision: domain::SOURCE_REVISION.into(),
                snapshot_revision: 1,
                deletion_watermark: 0,
                erased: vec![],
                next_after: None,
                items: vec![domain::Version {
                    record: sourceless,
                    sources: vec![],
                    recorded_until: None,
                    successor_id: None,
                }],
            },
        )
        .await
        .unwrap();
    assert_eq!(persisted(&f, now).await, (false, false));
    f.add(promoted(&f)).await;
    assert_eq!(persisted(&f, now).await, (true, false));
    assert_eq!(displayed(&f).await, (true, false));
    // Clears historical noise without waiting for a daily audit to complete.
    configure(&f, false).await;
    assert_eq!(displayed(&f).await, (false, false));
    assert_eq!(persisted(&f, now).await, (false, false));
    sqlx::query("DELETE FROM memory_quality_schedules")
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(persisted(&f, now).await, (false, false));
    configure(&f, true).await;
    // A blocked scheduler is still expected to audit: do not hide real outages.
    sqlx::query("UPDATE memory_quality_schedules SET last_state='blocked_policy_or_unavailable'")
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(persisted(&f, now).await, (true, false));
    // Read-only schedule scope and no visible data do not imply a missing audit.
    sqlx::query("UPDATE memory_quality_schedules SET scope=jsonb_set(scope,'{read_only}','true')")
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(persisted(&f, now).await, (false, false));
    configure(&f, true).await;
    sqlx::query("UPDATE memory_quality_schedules SET scope=jsonb_set(scope,'{sensitivities}','[\"normal\"]')").execute(&f.pool).await.unwrap();
    assert_eq!(persisted(&f, now).await, (false, false));
    configure(&f, true).await;
    // Real learning controls override an old stored schedule's fence.
    sqlx::query("UPDATE memory_item_store_state SET paused=true,policy_epochs=ARRAY[2,1,1]")
        .execute(&f.pool)
        .await
        .unwrap();
    let mut paused = f.fence.clone();
    paused.paused = true;
    paused.policy_epochs = vec![2, 1, 1];
    let value = Quality::new(f.store.clone())
        .alarms(&f.scope, &paused)
        .await
        .unwrap();
    assert!(value["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["code"].as_str().unwrap().starts_with("promotion_audit"))
        .all(|v| v["active"] == false));
}

#[tokio::test]
async fn promotion_audit_new_data_gets_a_daily_grace_without_midnight_noise() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let mut r = promoted(&f);
    r.created_at = formatted(OffsetDateTime::now_utc());
    f.add(r).await;
    configure(&f, true).await;
    let now = OffsetDateTime::now_utc();
    assert_eq!(persisted(&f, now).await, (false, false));
    assert_eq!(
        persisted(&f, now + time::Duration::hours(23)).await,
        (false, false)
    );
    assert_eq!(
        persisted(&f, now + time::Duration::hours(25)).await,
        (true, false)
    );
}

#[tokio::test]
async fn promotion_audit_precision_needs_full_sample_and_clears_on_recovery_or_expiry() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let mut sources = Vec::new();
    for _ in 0..10 {
        sources.push(f.add(promoted(&f)).await);
    }
    configure(&f, true).await;
    let (worker, model) = auditor(&f);
    // Nine valid negative judgments are retained but insufficient for a rate alarm.
    audit(&f, &worker, sources[..9].to_vec()).await;
    assert_eq!(
        persisted(&f, OffsetDateTime::now_utc()).await,
        (false, false)
    );
    audit(&f, &worker, sources.clone()).await;
    assert_eq!(displayed(&f).await, (false, true));
    assert_eq!(
        persisted(&f, OffsetDateTime::now_utc()).await,
        (false, true)
    );
    // Threshold is strictly below 90%; 9/10 passes and clears an active alarm.
    model.0.store(3, Ordering::SeqCst);
    audit(&f, &worker, sources.clone()).await;
    assert_eq!(
        persisted(&f, OffsetDateTime::now_utc()).await,
        (false, false)
    );
    model.0.store(0, Ordering::SeqCst);
    audit(&f, &worker, sources.clone()).await;
    assert_eq!(
        persisted(&f, OffsetDateTime::now_utc()).await,
        (false, true)
    );
    assert_eq!(
        persisted(&f, OffsetDateTime::now_utc() + time::Duration::days(8)).await,
        (true, false)
    );
    model.0.store(1, Ordering::SeqCst);
    audit(&f, &worker, sources).await;
    assert_eq!(
        persisted(&f, OffsetDateTime::now_utc()).await,
        (false, false)
    );
}

#[tokio::test]
async fn promotion_audit_failure_stays_honest_and_terminal_run_is_reconciled() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let source = f.add(promoted(&f)).await;
    configure(&f, true).await;
    let (worker, model) = auditor(&f);
    model.0.store(1, Ordering::SeqCst);
    audit(&f, &worker, vec![source.clone()]).await;
    assert_eq!(
        persisted(&f, OffsetDateTime::now_utc()).await,
        (false, false)
    );
    // Simulate a daily failed attempt following a recent good report.
    sqlx::query("DELETE FROM memory_quality_runs WHERE kind='promotion_audit'")
        .execute(&f.pool)
        .await
        .unwrap();
    model.0.store(2, Ordering::SeqCst);
    assert_eq!(worker.dispatch_learning().await.unwrap(), 1);
    assert!(worker.run_one().await.unwrap());
    assert_eq!(
        persisted(&f, OffsetDateTime::now_utc()).await,
        (true, false)
    );
    assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
    let (state, report): (String, Value) =
        sqlx::query_as("SELECT state,report FROM memory_quality_runs WHERE kind='promotion_audit'")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(state, "unavailable");
    assert_eq!(report["job_state"], "failed");
    assert_eq!(report["job_reason"], "invalid_output");
    assert_eq!(
        worker.dispatch_learning().await.unwrap(),
        0,
        "no extra paid retry"
    );
    model.0.store(1, Ordering::SeqCst);
    audit(&f, &worker, vec![source]).await;
    assert_eq!(
        persisted(&f, OffsetDateTime::now_utc()).await,
        (false, false)
    );
}
