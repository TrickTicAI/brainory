use super::*;
use crate::memory::{
    feedback::Feedback,
    jobs::{registry::Registry, Worker},
    quality::Quality,
    retrieval::Retrieval,
};
use memory_protocol::memory::retrieval::Recall;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
struct UsefulnessJudge {
    calls: AtomicUsize,
    behavior: AtomicUsize,
}
impl UsefulnessJudge {
    fn new(behavior: usize) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            behavior: AtomicUsize::new(behavior),
        })
    }
}
#[async_trait::async_trait]
impl crate::memory::ports::Model for UsefulnessJudge {
    fn cloud(&self) -> bool {
        false
    }
    async fn call(
        &self,
        p: &crate::memory::ports::Permit<'_>,
        surface: &str,
        input: &Value,
    ) -> std::result::Result<Value, crate::memory::jobs::registry::Failure> {
        assert!(p.internal);
        assert_eq!(surface, "memory.usefulness_judge");
        assert!(!input["evidence"]["run"]["summary"]
            .as_str()
            .unwrap()
            .contains("Asked:"));
        // Exercise the real provider's validation even with a local fake.
        crate::memory::providers::generation::request(input).unwrap();
        self.calls.fetch_add(1, Ordering::SeqCst);
        let (verdict, score) = match self.behavior.load(Ordering::SeqCst) {
            1 => return Err(crate::memory::jobs::registry::Failure::InvalidOutput),
            2 => ("negative", -0.8),
            3 => ("unknown", 0.0),
            4 => ("mixed", 0.2),
            5 => replay_verdict(&input["evidence"]),
            6 => return Err(crate::memory::jobs::registry::Failure::Quota),
            _ => ("positive", 0.8),
        };
        Ok(
            json!({"origin":"model","judged":true,"model":{"provider":"claude-subscription","model":"synthetic-judge","revision":"1"},"output":{"verdict":verdict,"score":score,"reason":"Synthetic observed outcome."}}),
        )
    }
}
#[tokio::test]
async fn final_handoff_dispatches_usefulness_once_and_exclusion_retires_its_votes() {
    let f = fixture().await;
    import_memory(&f).await;
    let session: Uuid =
        sqlx::query_scalar("SELECT session_id FROM memory_capture_sources WHERE id=$1")
            .bind(f.source)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let recall = Retrieval {
        store: f.capture.store.clone(),
        provider: None,
    }
    .recall(
        &f.scope,
        &f.fence,
        Recall {
            query: "synthetic".into(),
            session_id: Some(session),
            ..Default::default()
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(recall["items"].as_array().unwrap().len(), 1);
    let mut handoff = f.handoff().await;
    handoff.phase = "final".into();
    handoff.summary = "Result: Tests passed.\nAsked: Synthetic exact evidence title".into();
    let receipt = f
        .capture
        .handoff(&f.scope, &f.fence, handoff.clone())
        .await
        .unwrap();
    assert!(
        f.capture
            .handoff(&f.scope, &f.fence, handoff)
            .await
            .unwrap()
            .replayed
    );
    let implicit: f64 = sqlx::query_scalar(
        "SELECT score FROM memory_feedback WHERE handoff_id=$1 AND source='implicit.v2'",
    )
    .bind(receipt.id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(implicit, 0.0);
    let fake = UsefulnessJudge::new(0);
    let mut registry = Registry::default();
    crate::memory::jobs::processing::register(&mut registry);
    Feedback::new(f.capture.store.clone())
        .register_judge(&mut registry, fake.clone())
        .unwrap();
    let worker = Worker::new(f.pool.clone(), AuthoritySelection::OwnedFixture, registry);
    assert_eq!(worker.dispatch_learning().await.unwrap(), 0); // no egress configured
    sqlx::query("INSERT INTO memory_job_egress(binding_id,model_allowed) VALUES($1,true)")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(worker.dispatch_learning().await.unwrap(), 1);
    assert!(worker.run_one().await.unwrap());
    assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
    assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
    let state: String =
        sqlx::query_scalar("SELECT state FROM memory_feedback_judge_queue WHERE handoff_id=$1")
            .bind(receipt.id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(state, "completed");
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_feedback_eligible WHERE source='judged.v1'",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(count, 1);
    sqlx::query("UPDATE memory_capture_sources SET excluded=true WHERE id=$1")
        .bind(f.source)
        .execute(&f.pool)
        .await
        .unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_feedback_eligible")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

async fn import_memory(f: &Fixture) -> crate::memory::domain::Record {
    import_memories(f, 1).await.remove(0)
}
async fn import_memories(f: &Fixture, count: usize) -> Vec<crate::memory::domain::Record> {
    import_claim(f, count, "Synthetic durable memory lesson.").await
}
async fn import_claim(
    f: &Fixture,
    count: usize,
    claim: &str,
) -> Vec<crate::memory::domain::Record> {
    use crate::memory::domain::{self, Applicability, Record, Source, Version};
    use crate::memory::store::items::fixture::FixturePage;
    let mut record: Record = domain::tests::record();
    record.applicability = Applicability::Project {
        repository_id: f.observation.repository_id,
    };
    record.title = "Synthetic exact evidence title".into();
    record.content = claim.into();
    record.extensions.insert(
        "source_hash".into(),
        json!("c625e834c8a647c371d6fea9753413108aa92753798be7f3d3ba54c7cc243fb2e"),
    );
    record.read_only = false;
    record.pinned = false;
    record.trust_tier = "derived_trusted".into();
    record.source_authority = "agent".into();
    record.created_by_actor_type = "agent".into();
    record.confidence = "likely".into();
    let source = Source {
        id: "memsrc_synthetic".into(),
        incarnation_id: Uuid::new_v4(),
        source_type: "run".into(),
        source_id: "fixture-run".into(),
        trust_tier: "owner".into(),
        source_authority: "owner".into(),
        excerpt_ref: None,
        evidence_note: None,
        metadata: json!({}),
        created_at: record.created_at.clone(),
        extensions: Default::default(),
    };
    let records: Vec<Record> = (0..count)
        .map(|_| {
            let mut r = record.clone();
            r.id = format!("mem_{}", Uuid::new_v4());
            r.lineage_id = Uuid::new_v4();
            r.aliases.clear();
            r
        })
        .collect();
    let items: Vec<Version> = records
        .iter()
        .map(|r| {
            let mut source = source.clone();
            source.id = format!("memsrc_{}", Uuid::new_v4());
            source.incarnation_id = Uuid::new_v4();
            Version {
                record: r.clone(),
                sources: vec![source],
                recorded_until: None,
                successor_id: None,
            }
        })
        .collect();
    for page in items.chunks(200) {
        f.capture
            .store
            .import_fixture(
                &f.scope,
                &f.fence,
                FixturePage {
                    schema: domain::FIXTURE_SCHEMA.into(),
                    source_revision: domain::SOURCE_REVISION.into(),
                    snapshot_revision: 1,
                    deletion_watermark: 0,
                    items: page.to_vec(),
                    erased: vec![],
                    next_after: None,
                },
            )
            .await
            .unwrap();
    }
    records
}

async fn recall(f: &Fixture) -> Value {
    let session: Uuid =
        sqlx::query_scalar("SELECT session_id FROM memory_capture_sources WHERE id=$1")
            .bind(f.source)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    Retrieval {
        store: f.capture.store.clone(),
        provider: None,
    }
    .recall(
        &f.scope,
        &f.fence,
        Recall {
            query: "synthetic".into(),
            session_id: Some(session),
            ..Default::default()
        },
        false,
    )
    .await
    .unwrap()
}
async fn worker(f: &Fixture, fake: Arc<UsefulnessJudge>) -> Worker {
    let mut registry = Registry::default();
    crate::memory::jobs::processing::register(&mut registry);
    Feedback::new(f.capture.store.clone())
        .register_judge(&mut registry, fake)
        .unwrap();
    sqlx::query("INSERT INTO memory_job_egress(binding_id,model_allowed) VALUES($1,true)")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    Worker::new(f.pool.clone(), AuthoritySelection::OwnedFixture, registry)
}
async fn final_handoff(f: &Fixture) -> Receipt {
    let mut handoff = f.handoff().await;
    handoff.phase = "final".into();
    f.capture
        .handoff(&f.scope, &f.fence, handoff)
        .await
        .unwrap()
}
async fn queue_count(f: &Fixture) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM memory_feedback_judge_queue WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}
#[tokio::test]
async fn usefulness_is_once_per_memory_per_session_across_receipts_and_final_spans() {
    let f = fixture().await;
    import_memory(&f).await;
    recall(&f).await;
    let latest = recall(&f).await;
    let h = f.handoff().await;
    f.capture
        .handoff(&f.scope, &f.fence, h.clone())
        .await
        .unwrap();
    let mut compact = h.clone();
    compact.phase = "compact".into();
    f.capture
        .handoff(&f.scope, &f.fence, compact)
        .await
        .unwrap();
    assert_eq!(queue_count(&f).await, 0);
    f.capture
        .finalize(&f.scope, &f.fence, f.source)
        .await
        .unwrap();
    assert_eq!(queue_count(&f).await, 1);
    let receipt: Uuid = sqlx::query_scalar("SELECT receipt_id FROM memory_feedback_judge_queue")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(json!(receipt), latest["recall_id"]);
    recall(&f).await;
    // A second final span in the same session cannot supply another vote.
    let boundary = f.boundary(40, false).await.unwrap();
    let mut next = h;
    next.phase = "final".into();
    next.admission_id = boundary.admission_id.unwrap();
    next.start = boundary.start;
    next.end = boundary.end;
    f.capture
        .handoff(&f.scope, &f.fence, next.clone())
        .await
        .unwrap();
    assert!(
        f.capture
            .handoff(&f.scope, &f.fence, next)
            .await
            .unwrap()
            .replayed
    );
    assert_eq!(queue_count(&f).await, 1);
}
#[tokio::test]
async fn usefulness_failure_retries_after_backoff_without_fabricating_a_vote() {
    let behavior = 1;
    let f = fixture().await;
    import_memory(&f).await;
    recall(&f).await;
    final_handoff(&f).await;
    let fake = UsefulnessJudge::new(behavior);
    let worker = worker(&f, fake.clone()).await;
    assert_eq!(worker.dispatch_learning().await.unwrap(), 1);
    assert!(worker.run_one().await.unwrap());
    assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
    let (state, attempts, later): (String,i32,bool) = sqlx::query_as("SELECT state,attempts,available_at>clock_timestamp()+interval '90 seconds' FROM memory_feedback_judge_queue")
        .fetch_one(&f.pool).await.unwrap();
    assert_eq!((state.as_str(), attempts, later), ("pending", 1, true));
    let votes: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_feedback WHERE source='judged.v1'")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(votes, 0);
    let held: bool = sqlx::query_scalar(
        "SELECT payload IS NOT NULL FROM memory_jobs WHERE kind='memory.usefulness_judge'",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert!(!held);
    assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
    assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
    fake.behavior.store(0, Ordering::SeqCst);
    sqlx::query("UPDATE memory_feedback_judge_queue SET available_at=clock_timestamp()")
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(worker.dispatch_learning().await.unwrap(), 1);
    assert!(worker.run_one().await.unwrap());
    assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
    let jobs: Vec<(String,Option<Uuid>)> = sqlx::query_as("SELECT state,request_key FROM memory_jobs WHERE kind='memory.usefulness_judge' ORDER BY created_at,id")
        .fetch_all(&f.pool).await.unwrap();
    assert_eq!(jobs.len(), 2);
    assert_ne!(jobs[0].1, jobs[1].1);
    assert_eq!(jobs[1].0, "succeeded");
    let identity: Value =
        sqlx::query_scalar("SELECT model_identity FROM memory_feedback WHERE source='judged.v1'")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(
        identity,
        json!({"provider":"claude-subscription","model":"synthetic-judge","revision":"1",
            "rubric_sha256":crate::memory::providers::generation::rubric_sha256(memory_protocol::memory::providers::generation::Mode::Usefulness)})
    );
    // Preserve legacy identities as-is; an upgrade cannot invent provenance.
    sqlx::query("UPDATE memory_feedback SET model_identity=model_identity-'provider' WHERE binding_id=$1 AND source='judged.v1'")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    let before: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(f) FROM memory_feedback f WHERE binding_id=$1 ORDER BY id",
    )
    .bind(f.scope.binding_id)
    .fetch_all(&f.pool)
    .await
    .unwrap();
    sqlx::raw_sql("ALTER TABLE memory_jobs DROP CONSTRAINT memory_jobs_reason_check; ALTER TABLE memory_jobs ADD CONSTRAINT memory_jobs_reason_check CHECK(reason IN ('unavailable','version','retry_exhausted','permanent','policy','cancelled','timeout','transient','invalid_output','refused','outcome_unknown','quota','credentials'));")
        .execute(&f.pool).await.unwrap();
    sqlx::raw_sql(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../migrations/20261020004100_memory_judge_independence.sql"
    )))
    .execute(&f.pool)
    .await
    .unwrap();
    crate::db::run_migrations(&f.pool).await.unwrap();
    let after: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(f) FROM memory_feedback f WHERE binding_id=$1 ORDER BY id",
    )
    .bind(f.scope.binding_id)
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(before, after);
    let quality = Quality::new(f.capture.store.clone());
    assert_eq!(
        quality.scorecard(&f.scope, &f.fence, 7).await.unwrap()["today"]["inputs"]["judged_7d"]
            ["judged"],
        1
    );
    assert_eq!(quality.tick(&f.scope, &f.fence).await.unwrap()["cases"], 1);
    let cases: Value =
        sqlx::query_scalar("SELECT report->'cases' FROM memory_quality_runs WHERE kind='live_v1'")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(cases, 1);
}

#[tokio::test]
async fn usefulness_session_cap_counts_unique_memories_across_final_spans() {
    let f = fixture().await;
    let records = import_memories(&f, 205).await;
    let receipt = recall(&f).await;
    // Synthetic large delivery, using real item versions and an admitted receipt.
    let selection = json!(records
        .iter()
        .map(|r| json!({"id":r.id,"revision":r.revision}))
        .collect::<Vec<_>>());
    sqlx::query("UPDATE memory_retrieval_receipts SET selection=$2 WHERE id=$1")
        .bind(
            receipt["recall_id"]
                .as_str()
                .unwrap()
                .parse::<Uuid>()
                .unwrap(),
        )
        .bind(selection)
        .execute(&f.pool)
        .await
        .unwrap();
    let mut h = f.handoff().await;
    h.phase = "final".into();
    f.capture
        .handoff(&f.scope, &f.fence, h.clone())
        .await
        .unwrap();
    assert_eq!(queue_count(&f).await, 200);
    let b = f.boundary(40, false).await.unwrap();
    h.admission_id = b.admission_id.unwrap();
    h.start = b.start;
    h.end = b.end;
    f.capture.handoff(&f.scope, &f.fence, h).await.unwrap();
    assert_eq!(queue_count(&f).await, 200);
    let distinct: i64 =
        sqlx::query_scalar("SELECT count(DISTINCT item_id) FROM memory_feedback_judge_queue")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(distinct, 200);
}
#[tokio::test]
async fn automatic_negative_verdicts_feed_quality_then_archive_with_retained_evidence() {
    let mut f = fixture().await;
    // Five sessions on one day: this test is about the five-miss rule itself.
    sqlx::query("UPDATE memory_usefulness_grading SET regrade_after=interval '0'")
        .execute(&f.pool)
        .await
        .unwrap();
    let record = import_memory(&f).await;
    let fake = UsefulnessJudge::new(2);
    let worker = worker(&f, fake.clone()).await;
    for term in ["alpha", "beta", "gamma", "delta", "epsilon"] {
        if term != "alpha" {
            f.source = f
                .capture
                .register_attested(
                    &f.scope,
                    &f.fence,
                    AttestedSource {
                        session_id: Uuid::new_v4(),
                        observation: f.observation.clone(),
                        agent: "codex".into(),
                        client_version: VERSION,
                        run_id: None,
                        incarnation: Uuid::new_v4(),
                        lineage: Uuid::new_v4(),
                        excluded: false,
                        internal: false,
                    },
                )
                .await
                .unwrap();
            f.generation = Uuid::new_v4();
        }
        let session: Uuid =
            sqlx::query_scalar("SELECT session_id FROM memory_capture_sources WHERE id=$1")
                .bind(f.source)
                .fetch_one(&f.pool)
                .await
                .unwrap();
        let receipt = Retrieval {
            store: f.capture.store.clone(),
            provider: None,
        }
        .recall(
            &f.scope,
            &f.fence,
            Recall {
                query: format!("synthetic {term}"),
                session_id: Some(session),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
        assert_eq!(receipt["items"].as_array().unwrap().len(), 1);
        final_handoff(&f).await;
        assert_eq!(worker.dispatch_learning().await.unwrap(), 1);
        assert!(worker.run_one().await.unwrap());
    }
    assert_eq!(fake.calls.load(Ordering::SeqCst), 5);
    let quality = Quality::new(f.capture.store.clone());
    let scorecard = quality.scorecard(&f.scope, &f.fence, 7).await.unwrap();
    assert_eq!(scorecard["today"]["inputs"]["judged_7d"]["judged"], 5);
    assert_eq!(scorecard["today"]["inputs"]["judged_7d"]["positive"], 0);
    // The actual daily path consumes judge output. Recent use prevents archive.
    assert_eq!(quality.tick(&f.scope, &f.fence).await.unwrap()["cases"], 5);
    assert_eq!(
        f.capture
            .store
            .detail(&f.scope, &f.fence, &record.id)
            .await
            .unwrap()
            .record
            .status,
        "active"
    );
    // Rehearse the existing 30-day idle gate without waiting or live data.
    sqlx::query("UPDATE memory_retrieval_receipts SET created_at=clock_timestamp()-interval '31 days' WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    quality.tick(&f.scope, &f.fence).await.unwrap();
    let before = f
        .capture
        .store
        .detail(&f.scope, &f.fence, &record.id)
        .await
        .unwrap();
    let archived = before.successor_id.unwrap();
    assert_eq!(
        f.capture
            .store
            .detail(&f.scope, &f.fence, &archived)
            .await
            .unwrap()
            .record
            .status,
        "archived"
    );
    let evidence: Value = sqlx::query_scalar("SELECT evidence FROM memory_maintenance_evidence WHERE item_id=$1 AND action='archive_judged_misses'")
        .bind(&record.id).fetch_one(&f.pool).await.unwrap();
    assert_eq!(evidence["judged_negatives"], 5);
    assert_eq!(evidence["unused_30d"], true);
    assert_eq!(
        Feedback::new(f.capture.store.clone())
            .maintain(&f.scope, &f.fence)
            .await
            .unwrap()["archived"],
        0
    );
}
#[tokio::test]
async fn unknown_and_mixed_are_preserved_and_explicit_cancellation_does_not_retry() {
    for (behavior, signal, counted) in [(3, "unknown", 0), (4, "mixed", 1)] {
        let f = fixture().await;
        import_memory(&f).await;
        recall(&f).await;
        final_handoff(&f).await;
        let worker = worker(&f, UsefulnessJudge::new(behavior)).await;
        worker.dispatch_learning().await.unwrap();
        worker.run_one().await.unwrap();
        let verdict: String =
            sqlx::query_scalar("SELECT signal FROM memory_feedback WHERE source='judged.v1'")
                .fetch_one(&f.pool)
                .await
                .unwrap();
        assert_eq!(verdict, signal);
        assert_eq!(
            Quality::new(f.capture.store.clone())
                .scorecard(&f.scope, &f.fence, 7)
                .await
                .unwrap()["today"]["inputs"]["judged_7d"]["judged"],
            counted
        );
    }
    let f = fixture().await;
    import_memory(&f).await;
    recall(&f).await;
    final_handoff(&f).await;
    let fake = UsefulnessJudge::new(0);
    let worker = worker(&f, fake.clone()).await;
    worker.dispatch_learning().await.unwrap();
    sqlx::query("UPDATE memory_jobs SET state='cancelled',reason='cancelled',payload=NULL WHERE kind='memory.usefulness_judge'")
        .execute(&f.pool).await.unwrap();
    assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
    assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
    let attempts: i32 = sqlx::query_scalar("SELECT attempts FROM memory_feedback_judge_queue")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(attempts, 0);
}

#[tokio::test]
async fn usefulness_dispatch_recovery_reuses_the_persisted_request_key() {
    let f = fixture().await;
    import_memory(&f).await;
    recall(&f).await;
    final_handoff(&f).await;
    let fake = UsefulnessJudge::new(0);
    let worker = worker(&f, fake.clone()).await;
    assert_eq!(worker.dispatch_learning().await.unwrap(), 1);
    // Rehearse losing the submit acknowledgement before marking the queue row.
    sqlx::query("UPDATE memory_feedback_judge_queue SET state='pending',job_id=NULL")
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(worker.dispatch_learning().await.unwrap(), 1);
    let jobs: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_jobs WHERE kind='memory.usefulness_judge'")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(jobs, 1);
    assert!(worker.run_one().await.unwrap());
    assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
    assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
}

#[tokio::test]
async fn another_excluded_source_fences_the_whole_session_before_model_execution() {
    let f = fixture().await;
    import_memory(&f).await;
    recall(&f).await;
    final_handoff(&f).await;
    let fake = UsefulnessJudge::new(0);
    let worker = worker(&f, fake.clone()).await;
    worker.dispatch_learning().await.unwrap();
    let session: Uuid =
        sqlx::query_scalar("SELECT session_id FROM memory_capture_sources WHERE id=$1")
            .bind(f.source)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    f.capture
        .register_attested(
            &f.scope,
            &f.fence,
            AttestedSource {
                session_id: session,
                observation: f.observation.clone(),
                agent: "codex".into(),
                client_version: VERSION,
                run_id: None,
                incarnation: Uuid::new_v4(),
                lineage: Uuid::new_v4(),
                excluded: true,
                internal: false,
            },
        )
        .await
        .unwrap();
    assert!(worker.run_one().await.unwrap());
    assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
    assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
    let votes: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_feedback WHERE source='judged.v1'")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(votes, 0);
}

#[tokio::test]
async fn usefulness_retry_does_not_mutate_a_different_runtime_home() {
    let f = fixture().await;
    import_memory(&f).await;
    recall(&f).await;
    final_handoff(&f).await;
    let worker = worker(&f, UsefulnessJudge::new(1)).await;
    worker.dispatch_learning().await.unwrap();
    worker.run_one().await.unwrap();
    // An owned-fixture worker cannot reset a serving home's queue metadata.
    sqlx::query("UPDATE memory_item_store_state SET fixture_only=false WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
    let row: (String, i32) =
        sqlx::query_as("SELECT state,attempts FROM memory_feedback_judge_queue")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(row, ("submitted".into(), 0));
}

// A deterministic provider double recognizes the observed actions in this
// invented corpus. It tests evidence delivery and abstention, not LLM accuracy.
const REPLAY: [(&str, &str); 10] = [
    (
        "Created a disposable database, ran the migration tests there, and all passed.",
        "positive",
    ),
    (
        "Connected to port 8123 and the service health check passed.",
        "positive",
    ),
    (
        "Created the task checkout with agent-worktree.sh and verified its branch before editing.",
        "positive",
    ),
    (
        "Enabled the compatibility flag and the parser fixture passed.",
        "positive",
    ),
    (
        "The legacy flag failed because this tool removed it; reran successfully with its replacement.",
        "negative",
    ),
    (
        "The v1 endpoint returned 404 on this version; switched to v2 and got the expected response.",
        "negative",
    ),
    (
        "Migrations succeeded in the documented order; the verification query failed and needed repair.",
        "mixed",
    ),
    ("Session tool activity.", "unknown"),
    ("Only edited the unrelated page colors.", "unknown"),
    (
        "Asked: Created a disposable database, ran the migration tests there, and all passed.",
        "unknown",
    ),
];
fn replay_verdict(evidence: &Value) -> (&'static str, f64) {
    let summaries = std::iter::once(&evidence["run"])
        .chain(
            evidence["post_injection_spans"]
                .as_array()
                .into_iter()
                .flatten(),
        )
        .filter_map(|run| run["summary"].as_str())
        .collect::<Vec<_>>();
    for (observed, expected) in &REPLAY[..7] {
        if summaries.contains(observed) {
            return (
                expected,
                match *expected {
                    "positive" => 0.8,
                    "negative" => -0.8,
                    _ => 0.2,
                },
            );
        }
    }
    ("unknown", 0.0)
}

#[tokio::test]
async fn usefulness_synthetic_replay_recovers_decisive_spans_and_keeps_honest_unknowns() {
    let mut decisive = 0;
    let claims = [
        "Run tests using an isolated disposable database.",
        "The synthetic service listens on port 8123.",
        "Create a task checkout with the documented worktree command and verify its branch.",
        "The parser fixture needs the saved compatibility flag.",
        "Use the legacy command flag for the synthetic tool.",
        "Use the saved v1 endpoint for the synthetic service.",
        "Apply migrations in order and then run the saved verification query.",
        "Run tests using an isolated disposable database.",
        "Run tests using an isolated disposable database.",
        "Run tests using an isolated disposable database.",
    ];
    for ((observation, expected), claim) in REPLAY.into_iter().zip(claims) {
        let f = fixture().await;
        import_claim(&f, 1, claim).await;
        let mut checkpoint = f.handoff().await;
        checkpoint.phase = "checkpoint".into();
        checkpoint.summary = REPLAY[0].0.into();
        f.capture
            .handoff(&f.scope, &f.fence, checkpoint.clone())
            .await
            .unwrap();
        // Earlier observed activity cannot supply post-delivery evidence.
        recall(&f).await;
        let b = f.boundary(40, false).await.unwrap();
        checkpoint.admission_id = b.admission_id.unwrap();
        checkpoint.start = b.start;
        checkpoint.end = b.end;
        checkpoint.summary = observation.into();
        f.capture
            .handoff(&f.scope, &f.fence, checkpoint.clone())
            .await
            .unwrap();
        let b = f.boundary(60, false).await.unwrap();
        let mut final_span = checkpoint;
        final_span.phase = "final".into();
        final_span.admission_id = b.admission_id.unwrap();
        final_span.start = b.start;
        final_span.end = b.end;
        final_span.summary = "Finished. See earlier checks.".into();
        // The old final-only envelope has lost the observation in every case.
        assert_eq!(
            replay_verdict(&json!({"run":{"summary":final_span.summary}})).0,
            "unknown"
        );
        f.capture
            .handoff(&f.scope, &f.fence, final_span)
            .await
            .unwrap();
        let worker = worker(&f, UsefulnessJudge::new(5)).await;
        assert_eq!(worker.dispatch_learning().await.unwrap(), 1);
        assert!(worker.run_one().await.unwrap());
        let signal: String =
            sqlx::query_scalar("SELECT signal FROM memory_feedback WHERE source='judged.v1'")
                .fetch_one(&f.pool)
                .await
                .unwrap();
        assert_eq!(signal, expected);
        decisive += usize::from(signal != "unknown");
    }
    assert_eq!(decisive, 7);
    assert!(decisive * 100 / REPLAY.len() >= 60);
}

#[tokio::test]
async fn usefulness_normal_day_drains_with_bounded_admission_and_honest_queue_age() {
    // 219 delivered memories: the reported 65 completed plus 154 waiting.
    let mut batches = 0;
    for count in [200, 19] {
        batches += drain_synthetic_day(count).await;
    }
    assert_eq!(batches, 13);
    assert!(219 * 190 + batches * 30 < 24 * 60 * 60);
}

async fn drain_synthetic_day(count: usize) -> usize {
    let f = fixture().await;
    let records = import_memories(&f, count).await;
    let receipt = recall(&f).await;
    sqlx::query("UPDATE memory_retrieval_receipts SET selection=$2 WHERE id=$1")
        .bind(
            receipt["recall_id"]
                .as_str()
                .unwrap()
                .parse::<Uuid>()
                .unwrap(),
        )
        .bind(json!(records
            .iter()
            .map(|r| json!({"id":r.id,"revision":r.revision}))
            .collect::<Vec<_>>()))
        .execute(&f.pool)
        .await
        .unwrap();
    final_handoff(&f).await;
    let fake = UsefulnessJudge::new(0);
    let worker = worker(&f, fake.clone()).await;
    let quality = Quality::new(f.capture.store.clone());
    sqlx::query(
        "UPDATE memory_feedback_judge_queue SET created_at=clock_timestamp()-interval '2 hours'",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    let before = quality.scorecard(&f.scope, &f.fence, 7).await.unwrap();
    let queue = &before["today"]["inputs"]["judge_queue"];
    assert_eq!(queue["pending"], count);
    assert_eq!(queue["over_one_hour"], count);
    assert!(queue["oldest_age_seconds"].as_f64().unwrap() >= 7200.0);
    let readable = quality.report(&f.scope, &f.fence).await.unwrap();
    assert!(readable["reasons"].as_array().unwrap().iter().any(|r| r
        .as_str()
        .is_some_and(|r| r.contains("oldest has waited 120 minutes"))));
    assert_eq!(readable["judge_queue"]["pending"], count);
    quality.tick(&f.scope, &f.fence).await.unwrap();
    let alarm = || {
        sqlx::query_scalar::<_, bool>(
            "SELECT active FROM memory_quality_alarms WHERE code='judge_latency_over_one_hour'",
        )
    };
    assert!(alarm().fetch_one(&f.pool).await.unwrap());
    // A full global queue returns partial progress, preserving later dispatch.
    sqlx::query("UPDATE memory_job_limits SET max_pending=3,concurrency=2")
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(worker.dispatch_learning().await.unwrap(), 3);
    assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
    let first = worker.claim().await.unwrap().unwrap();
    let second = worker.claim().await.unwrap().unwrap();
    assert!(worker.claim().await.unwrap().is_none());
    worker.execute(first).await.unwrap();
    worker.execute(second).await.unwrap();
    assert!(worker.run_one().await.unwrap());
    sqlx::query("UPDATE memory_job_limits SET max_pending=256,concurrency=4")
        .execute(&f.pool)
        .await
        .unwrap();
    let mut batches = 1;
    while worker.dispatch_learning().await.unwrap() > 0 {
        batches += 1;
        assert!(batches <= 12);
        // Stop refilling while this binding already has 20 outstanding jobs.
        assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
        while worker.run_one().await.unwrap() {}
    }
    assert_eq!(fake.calls.load(Ordering::SeqCst), count);
    let after = quality.scorecard(&f.scope, &f.fence, 7).await.unwrap();
    assert_eq!(after["today"]["inputs"]["judge_queue"]["pending"], 0);
    assert_eq!(after["today"]["inputs"]["judge_queue"]["submitted"], 0);
    assert!(after["today"]["inputs"]["judge_queue"]["oldest_age_seconds"].is_null());
    quality.tick(&f.scope, &f.fence).await.unwrap();
    assert!(!alarm().fetch_one(&f.pool).await.unwrap());
    // Conservative capacity bound: one available runner, full 190-second
    // handler windows, plus dispatch ticks; excludes provider outages/quotas.
    assert!(count * 190 + batches * 30 < 24 * 60 * 60);
    batches
}

#[path = "session_attribution.rs"]
mod session_attribution;

#[tokio::test]
async fn usefulness_stale_groups_renew_and_never_hide_fresh_work() {
    let f = fixture().await;
    import_memory(&f).await;
    recall(&f).await;
    let final_span = final_handoff(&f).await;
    let fake = UsefulnessJudge::new(0);
    let worker = worker(&f, fake.clone()).await;
    // Four stale scope groups sort before the real admitted group. Each retains
    // the same exact source/session; its original current admission can renew it.
    // They were visited earlier: new groups must not always jump ahead of them.
    for n in 1..=4 {
        let admission = Uuid::new_v4();
        let handoff = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_capture_admissions(id,source_id,generation,start_offset,end_offset,fence,observation,expires_at,scope,credential_id) SELECT $2,ca.source_id,ca.generation,ca.start_offset,ca.end_offset,ca.fence,ca.observation,ca.expires_at,jsonb_set(ca.scope,'{grant_revision}',to_jsonb($3::bigint)),ca.credential_id FROM memory_capture_admissions ca JOIN memory_capture_handoffs h ON h.admission_id=ca.id WHERE h.id=$1")
            .bind(final_span.id).bind(admission).bind(100_i64+n).execute(&f.pool).await.unwrap();
        sqlx::query("INSERT INTO memory_capture_handoffs(id,source_id,admission_id,generation,start_offset,end_offset,phase,request_mac,payload,observation) SELECT $2,source_id,$3,$2,start_offset,end_offset,phase,request_mac,payload,observation FROM memory_capture_handoffs WHERE id=$1")
            .bind(final_span.id).bind(handoff).bind(admission).execute(&f.pool).await.unwrap();
        sqlx::query("INSERT INTO memory_feedback_judge_queue(handoff_id,receipt_id,item_id,item_revision,binding_id,created_at,dispatch_at) SELECT $2,receipt_id,item_id,item_revision,binding_id,created_at-interval '1 hour',created_at-interval '30 minutes' FROM memory_feedback_judge_queue WHERE handoff_id=$1")
            .bind(final_span.id).bind(handoff).execute(&f.pool).await.unwrap();
    }
    assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
    let renewed: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_feedback_judge_queue WHERE renewals=1")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(renewed, 4);
    assert_eq!(worker.dispatch_learning().await.unwrap(), 5);
    while worker.run_one().await.unwrap() {}
    let waiting: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_feedback_judge_queue WHERE state IN ('pending','submitted')",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(waiting, 0);
}

#[tokio::test]
async fn usefulness_stale_item_settles_with_a_visible_reason() {
    let f = fixture().await;
    import_memory(&f).await;
    recall(&f).await;
    final_handoff(&f).await;
    let worker = worker(&f, UsefulnessJudge::new(0)).await;
    sqlx::query("UPDATE memory_feedback_judge_queue SET item_revision=item_revision+1")
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
    let row: (String, String) =
        sqlx::query_as("SELECT state,settlement_reason FROM memory_feedback_judge_queue")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(row, ("settled".into(), "conflict".into()));
    assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
    let report = Quality::new(f.capture.store.clone())
        .report(&f.scope, &f.fence)
        .await
        .unwrap();
    assert_eq!(report["judge_queue"]["conflict"], 1);
    assert_eq!(report["judge_queue"]["pending"], 0);
}

#[tokio::test]
async fn usefulness_quota_keeps_the_job_and_resumes_without_a_false_vote() {
    let f = fixture().await;
    import_memory(&f).await;
    recall(&f).await;
    final_handoff(&f).await;
    let fake = UsefulnessJudge::new(6);
    let worker = worker(&f, fake.clone()).await;
    assert_eq!(worker.dispatch_learning().await.unwrap(), 1);
    assert!(worker.run_one().await.unwrap());
    assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
    let row:(String,i32,bool)=sqlx::query_as("SELECT state,attempts,payload IS NOT NULL FROM memory_jobs WHERE kind='memory.usefulness_judge'").fetch_one(&f.pool).await.unwrap();
    assert_eq!(row, ("queued".into(), 0, true));
    fake.behavior.store(0, Ordering::SeqCst);
    sqlx::query("UPDATE memory_jobs SET available_at=clock_timestamp()")
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(worker.run_one().await.unwrap());
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_jobs WHERE kind='memory.usefulness_judge'")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(count, 1);
    let complete: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_feedback_judge_queue WHERE state='completed'",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(complete, 1);
}

#[tokio::test]
async fn usefulness_waiting_without_model_success_is_visible_as_a_stall() {
    let f = fixture().await;
    import_memory(&f).await;
    recall(&f).await;
    final_handoff(&f).await;
    sqlx::query(
        "UPDATE memory_feedback_judge_queue SET created_at=clock_timestamp()-interval '2 hours'",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    let quality = Quality::new(f.capture.store.clone());
    let report = quality.report(&f.scope, &f.fence).await.unwrap();
    assert_eq!(report["judge_queue"]["background"]["stalled"], true);
    let alarms = quality.alarms(&f.scope, &f.fence).await.unwrap();
    assert!(alarms["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["code"] == "background_model_stalled" && v["active"] == true));
    let worker = worker(&f, UsefulnessJudge::new(0)).await;
    worker.dispatch_learning().await.unwrap();
    worker.run_one().await.unwrap();
    let report = quality.report(&f.scope, &f.fence).await.unwrap();
    assert_eq!(report["judge_queue"]["background"]["stalled"], false);
}

#[tokio::test]
async fn usefulness_policy_cancelled_job_re_admits_after_backoff() {
    let f = fixture().await;
    import_memory(&f).await;
    recall(&f).await;
    final_handoff(&f).await;
    let fake = UsefulnessJudge::new(0);
    let worker = worker(&f, fake.clone()).await;
    assert_eq!(worker.dispatch_learning().await.unwrap(), 1);
    let old: Uuid = sqlx::query_scalar("SELECT job_id FROM memory_feedback_judge_queue")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    // A real egress-generation refresh scrubs the old job immediately.
    sqlx::query("UPDATE memory_job_egress SET model_allowed=model_allowed")
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
    let row: (String, i32, bool) = sqlx::query_as(
        "SELECT state,attempts,available_at>clock_timestamp() FROM memory_feedback_judge_queue",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(row, ("pending".into(), 1, true));
    assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
    sqlx::query("UPDATE memory_feedback_judge_queue SET available_at=clock_timestamp()")
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(worker.dispatch_learning().await.unwrap(), 1);
    let new: Uuid = sqlx::query_scalar("SELECT job_id FROM memory_feedback_judge_queue")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_ne!(old, new);
    assert!(worker.run_one().await.unwrap());
    assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
    assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
}

#[tokio::test]
async fn usefulness_expired_renewal_settles_instead_of_hiding_from_dispatch() {
    let f = fixture().await;
    import_memory(&f).await;
    recall(&f).await;
    let handoff = final_handoff(&f).await;
    let admission = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_capture_admissions(id,source_id,generation,start_offset,end_offset,fence,observation,expires_at,scope,credential_id) SELECT $2,ca.source_id,ca.generation,ca.start_offset,ca.end_offset,ca.fence,ca.observation,clock_timestamp()-interval '1 second',ca.scope,ca.credential_id FROM memory_capture_admissions ca JOIN memory_capture_handoffs h ON h.admission_id=ca.id WHERE h.id=$1")
        .bind(handoff.id).bind(admission).execute(&f.pool).await.unwrap();
    sqlx::query("UPDATE memory_feedback_judge_queue SET renewed_admission_id=$1,renewals=1")
        .bind(admission)
        .execute(&f.pool)
        .await
        .unwrap();
    let worker = worker(&f, UsefulnessJudge::new(0)).await;
    assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
    let row: (String, String) =
        sqlx::query_as("SELECT state,settlement_reason FROM memory_feedback_judge_queue")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(row, ("settled".into(), "expired".into()));
}

#[tokio::test]
async fn usefulness_survives_midnight_snapshot_and_benign_grant_refresh() {
    let f = fixture().await;
    import_memory(&f).await;
    recall(&f).await;
    final_handoff(&f).await;
    let sweep = time::OffsetDateTime::now_utc();
    let midnight = sweep.date().with_time(time::Time::MIDNIGHT).assume_utc();
    // Only the fresh handoff makes this binding eligible. Keep the handoff
    // fresh for the usefulness worker that consumes it after the snapshot.
    sqlx::query("UPDATE memory_recall_observations SET created_at=$2 WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .bind(sweep - time::Duration::days(31))
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_facade_bindings SET registered_at=$2 WHERE id=$1")
        .bind(f.scope.binding_id)
        .bind(midnight - time::Duration::days(2))
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_scorecard_schedule SET day=$2,next_at=$3 WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .bind((midnight - time::Duration::days(1)).date())
        .bind(midnight)
        .execute(&f.pool)
        .await
        .unwrap();
    let fake = UsefulnessJudge::new(0);
    let worker = worker(&f, fake.clone()).await;
    assert_eq!(worker.dispatch_learning().await.unwrap(), 1);
    let context = f.capture.store.context();
    assert_eq!(
        crate::memory::service::snapshot_due_at(context, midnight - time::Duration::seconds(1))
            .await
            .unwrap(),
        0
    );
    // Expiry extension does not change the granted permissions or generation.
    sqlx::query(
        "UPDATE memory_facade_grants SET expires_at=expires_at+interval '1 day' WHERE id=$1",
    )
    .bind(f.grant)
    .execute(&f.pool)
    .await
    .unwrap();
    assert_eq!(
        crate::memory::service::snapshot_due_at(context, sweep)
            .await
            .unwrap(),
        1
    );
    let snapshot_state: String =
        sqlx::query_scalar("SELECT last_state FROM memory_scorecard_schedule WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(snapshot_state, "completed");
    let state: String =
        sqlx::query_scalar("SELECT state FROM memory_jobs WHERE kind='memory.usefulness_judge'")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(state, "queued");
    assert!(worker.run_one().await.unwrap());
    assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn usefulness_policy_retry_never_bypasses_revocation_or_source_exclusion() {
    for revoked in [true, false] {
        let f = fixture().await;
        import_memory(&f).await;
        recall(&f).await;
        final_handoff(&f).await;
        let fake = UsefulnessJudge::new(0);
        let worker = worker(&f, fake.clone()).await;
        worker.dispatch_learning().await.unwrap();
        if revoked {
            sqlx::query("UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE id=$1")
                .bind(f.grant)
                .execute(&f.pool)
                .await
                .unwrap();
        } else {
            sqlx::query("UPDATE memory_capture_sources SET excluded=true WHERE id=$1")
                .bind(f.source)
                .execute(&f.pool)
                .await
                .unwrap();
        }
        worker.dispatch_learning().await.unwrap();
        sqlx::query("UPDATE memory_feedback_judge_queue SET available_at=clock_timestamp()")
            .execute(&f.pool)
            .await
            .unwrap();
        worker.dispatch_learning().await.unwrap();
        assert!(!worker.run_one().await.unwrap());
        assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn usefulness_hourly_alarms_raise_and_clear_without_daily_quality_or_provider_calls() {
    let f = fixture().await;
    import_memory(&f).await;
    recall(&f).await;
    final_handoff(&f).await;
    // Keep the grant live throughout the simulated hour; ordinary quality is disabled.
    sqlx::query("UPDATE memory_facade_grants SET expires_at=clock_timestamp()+interval '1 day'")
        .execute(&f.pool)
        .await
        .unwrap();
    let quality = Quality::new(f.capture.store.clone());
    quality
        .configure(&f.scope, &f.fence, false, 86400)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE memory_feedback_judge_queue SET created_at=clock_timestamp()-interval '3 hours'",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    // 20 real-shaped hook observations with no delivered items.
    sqlx::query("INSERT INTO memory_retrieval_receipts(id,binding_id,actor_id,selection,purpose,hook,created_at,source_revision) SELECT gen_random_uuid(),$1,$2,'[]','recall',true,clock_timestamp()-interval '1 minute',1 FROM generate_series(1,20)")
        .bind(f.scope.binding_id).bind(f.scope.actor_id).execute(&f.pool).await.unwrap();
    let now = time::OffsetDateTime::now_utc();
    let context = f.capture.store.context();
    assert_eq!(
        crate::memory::service::alarms_due_at(context, now)
            .await
            .unwrap(),
        1
    );
    let codes = vec![
        "judge_latency_over_one_hour",
        "background_model_stalled",
        "usefulness_judge_stalled",
        "automatic_injection_near_zero",
    ];
    let active: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_quality_alarms WHERE code=ANY($1) AND active",
    )
    .bind(&codes)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(active, 4);
    assert_eq!(
        crate::memory::service::alarms_due_at(context, now + time::Duration::minutes(59))
            .await
            .unwrap(),
        0
    );
    let fake = UsefulnessJudge::new(0);
    let worker = worker(&f, fake.clone()).await;
    assert_eq!(worker.dispatch_learning().await.unwrap(), 1);
    assert!(worker.run_one().await.unwrap());
    // A new nonempty hook receipt clears the delivery-rate threshold.
    sqlx::query(
        "UPDATE memory_retrieval_receipts SET hook=true WHERE jsonb_array_length(selection)>0",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO memory_retrieval_receipts(id,binding_id,actor_id,selection,purpose,hook,created_at,source_revision) SELECT gen_random_uuid(),binding_id,actor_id,selection,'recall',true,clock_timestamp(),1 FROM memory_retrieval_receipts WHERE jsonb_array_length(selection)>0 LIMIT 2").execute(&f.pool).await.unwrap();
    // Ensure enough nonempty lookups to exceed 10% without changing old observations.
    sqlx::query("INSERT INTO memory_retrieval_receipts(id,binding_id,actor_id,selection,purpose,hook,created_at,source_revision) SELECT gen_random_uuid(),binding_id,actor_id,selection,'recall',true,clock_timestamp(),1 FROM memory_retrieval_receipts WHERE jsonb_array_length(selection)>0 LIMIT 2").execute(&f.pool).await.unwrap();
    assert_eq!(
        crate::memory::service::alarms_due_at(context, now + time::Duration::hours(1))
            .await
            .unwrap(),
        1
    );
    let active: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_quality_alarms WHERE code=ANY($1) AND active",
    )
    .bind(&codes)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(active, 0);
    assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
    let runs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_quality_runs WHERE kind IN ('live_v1','pulse','thresholds')",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(runs, 0);
}

#[tokio::test]
async fn usefulness_cancelled_unattached_submission_recovers_by_durable_key() {
    let f = fixture().await;
    import_memory(&f).await;
    recall(&f).await;
    final_handoff(&f).await;
    let fake = UsefulnessJudge::new(0);
    let worker = worker(&f, fake.clone()).await;
    assert_eq!(worker.dispatch_learning().await.unwrap(), 1);
    // Simulate loss after job commit but before queue attachment, then refresh.
    sqlx::query("UPDATE memory_feedback_judge_queue SET state='pending',job_id=NULL")
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_job_egress SET model_allowed=model_allowed")
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
    sqlx::query("UPDATE memory_feedback_judge_queue SET available_at=clock_timestamp()")
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(worker.dispatch_learning().await.unwrap(), 1);
    assert!(worker.run_one().await.unwrap());
    assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
    let states: Vec<String> = sqlx::query_scalar(
        "SELECT state FROM memory_jobs WHERE kind='memory.usefulness_judge' ORDER BY created_at",
    )
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(states, vec!["cancelled", "succeeded"]);
}

#[path = "grade_lifecycle.rs"]
mod grade_lifecycle;

#[tokio::test]
async fn automatic_grading_switch_keeps_implicit_feedback_without_creating_work() {
    let f = fixture().await;
    sqlx::query("UPDATE memory_usefulness_grading SET enabled=false WHERE singleton")
        .execute(&f.pool)
        .await
        .unwrap();
    import_memory(&f).await;
    recall(&f).await;
    let mut handoff = f.handoff().await;
    handoff.phase = "final".into();
    f.capture
        .handoff(&f.scope, &f.fence, handoff.clone())
        .await
        .unwrap();
    recall(&f).await;
    let b = f.boundary(40, false).await.unwrap();
    handoff.admission_id = b.admission_id.unwrap();
    handoff.start = b.start;
    handoff.end = b.end;
    f.capture
        .handoff(&f.scope, &f.fence, handoff)
        .await
        .unwrap();
    let feedback: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_feedback WHERE source='implicit.v2'")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(feedback, 1);
    assert_eq!(queue_count(&f).await, 0);
    let fake = UsefulnessJudge::new(0);
    let w = worker(&f, fake.clone()).await;
    assert_eq!(w.dispatch_learning().await.unwrap(), 0);
    assert!(!w.run_one().await.unwrap());
    assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn automatic_grading_switch_settles_old_work_and_preserves_grades() {
    let f = fixture().await;
    let records = import_memories(&f, 3).await;
    let receipt = recall(&f).await;
    let selection: Vec<_> = records
        .iter()
        .map(|r| json!({"id":r.id,"revision":r.revision}))
        .collect();
    sqlx::query("UPDATE memory_retrieval_receipts SET selection=$2 WHERE id=$1")
        .bind(
            receipt["recall_id"]
                .as_str()
                .unwrap()
                .parse::<Uuid>()
                .unwrap(),
        )
        .bind(json!(selection))
        .execute(&f.pool)
        .await
        .unwrap();
    final_handoff(&f).await;
    sqlx::query("UPDATE memory_feedback_judge_queue SET available_at=now()+interval '1 day' WHERE item_id=$1")
        .bind(&records[2].id).execute(&f.pool).await.unwrap();
    let fake = UsefulnessJudge::new(0);
    let w = worker(&f, fake.clone()).await;
    assert_eq!(w.dispatch_learning().await.unwrap(), 2);
    assert!(w.run_one().await.unwrap());
    let claim = w.claim().await.unwrap().unwrap();
    let grade: Value =
        sqlx::query_scalar("SELECT to_jsonb(f) FROM memory_feedback f WHERE source='judged.v1'")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    sqlx::query("UPDATE memory_feedback_judge_queue SET created_at=now()-interval '3 hours' WHERE state <> 'completed'")
        .execute(&f.pool).await.unwrap();
    sqlx::query("UPDATE memory_usefulness_grading SET enabled=false WHERE singleton")
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(w.execute(claim).await.is_err());
    assert_eq!(w.dispatch_learning().await.unwrap(), 0);
    assert!(!w.run_one().await.unwrap());
    assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
    let quality = Quality::new(f.capture.store.clone());
    let report = quality.report(&f.scope, &f.fence).await.unwrap();
    assert_eq!(report["judge_queue"]["switched_off"], 2);
    let alarms = quality.alarms(&f.scope, &f.fence).await.unwrap();
    for code in [
        "usefulness_judge_stalled",
        "judge_latency_over_one_hour",
        "background_model_stalled",
    ] {
        let alarm = alarms["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["code"] == code)
            .unwrap();
        assert_eq!(alarm["active"], false, "{code}");
    }
    sqlx::query("UPDATE memory_usefulness_grading SET enabled=true WHERE singleton")
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(w.dispatch_learning().await.unwrap(), 0);
    let grades: Vec<Value> =
        sqlx::query_scalar("SELECT to_jsonb(f) FROM memory_feedback f WHERE source='judged.v1'")
            .fetch_all(&f.pool)
            .await
            .unwrap();
    assert_eq!(grades, vec![grade]);
}

#[tokio::test]
async fn automatic_grading_switch_first_sweep_settles_pre_upgrade_backlog() {
    let f = fixture().await;
    import_memory(&f).await;
    recall(&f).await;
    final_handoff(&f).await;
    let fake = UsefulnessJudge::new(0);
    let w = worker(&f, fake.clone()).await;
    assert_eq!(w.dispatch_learning().await.unwrap(), 1);
    // An upgrade introduces the singleton already off. Recreate that initial
    // row without invoking the operator's on-to-off transition in this fixture.
    sqlx::raw_sql("DELETE FROM memory_usefulness_grading; INSERT INTO memory_usefulness_grading(enabled) VALUES(false)")
        .execute(&f.pool).await.unwrap();
    sqlx::query("UPDATE memory_feedback_judge_queue SET created_at=now()-interval '3 hours'")
        .execute(&f.pool)
        .await
        .unwrap();
    let alarms = Quality::new(f.capture.store.clone())
        .alarms(&f.scope, &f.fence)
        .await
        .unwrap();
    for code in ["usefulness_judge_stalled", "judge_latency_over_one_hour"] {
        assert!(alarms["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["code"] == code && a["active"] == false));
    }
    assert!(!w.run_one().await.unwrap());
    assert_eq!(w.dispatch_learning().await.unwrap(), 0);
    let settled: (String, String, String) = sqlx::query_as(
        "SELECT q.state,q.settlement_reason,j.state FROM memory_feedback_judge_queue q JOIN memory_jobs j ON j.id=q.job_id"
    ).fetch_one(&f.pool).await.unwrap();
    assert_eq!(
        settled,
        ("settled".into(), "switched_off".into(), "cancelled".into())
    );
    assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
}
