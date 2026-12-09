//! Benchmark-only entry point compiled against the release under test. The
//! caller supplies an attested scratch database and an admitted capture cohort.
//! The normal Worker submits, admits and executes every capture and judgment.
use anyhow::ensure;
use memory_protocol::{
    memory::jobs::{Reference, Submission, VERSION},
    Uuid,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use std::{collections::HashSet, env, fs, path::Path, sync::Arc, time::Duration};
type Worker = Arc<tricktic_memory::memory::jobs::Worker>;

async fn submit(
    db: &PgPool,
    worker: &Worker,
    kind: &str,
    subject: &str,
) -> anyhow::Result<Option<Uuid>> {
    let surface = if kind == "memory.consolidate" {
        "memory.distill"
    } else {
        "memory.distill_quality_judge"
    };
    let row = sqlx::query(
        "SELECT q.id, q.reference, q.payload, e.revision
         FROM memory_learning_queue q JOIN memory_job_egress e USING(binding_id)
         WHERE q.state='pending' AND q.kind=$2 AND q.subject=$1
           AND e.model_allowed AND q.expires_at>clock_timestamp()
           AND EXISTS (SELECT FROM memory_provider_assignments m
                       WHERE m.binding_id=q.binding_id AND m.surface=$3
                         AND m.active->>'state'='model')",
    )
    .bind(subject)
    .bind(kind)
    .bind(surface)
    .fetch_optional(db)
    .await?;
    let Some(row) = row else {
        println!("unavailable {kind}");
        return Ok(None);
    };
    let mut reference: Reference = serde_json::from_value(row.try_get("reference")?)?;
    ensure!(
        reference.sources.len() == 1 && reference.sources[0].id == subject,
        "source_mismatch"
    );
    reference.egress_revision = row.try_get("revision")?;
    let qid: Uuid = row.try_get("id")?;
    let payload: Value = row.try_get("payload")?;
    let key = Sha256::digest(format!(
        "memory-learning.v1:{kind}:{}:{qid}",
        reference.scope.binding_id
    ));
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&key[..16]);
    let submission = Submission {
        version: VERSION,
        kind: kind.into(),
        idempotency_key: Uuid::from_bytes(bytes),
        reference,
        payload,
    };
    let receipt = match worker.submit(submission).await {
        Ok(v) => v,
        Err(e) => {
            println!("submit_refused {e}");
            return Ok(None);
        }
    };
    sqlx::query("UPDATE memory_learning_queue SET state='submitted',job_id=$2 WHERE id=$1 AND state='pending'")
        .bind(qid)
        .bind(receipt.id)
        .execute(db)
        .await?;
    Ok(Some(receipt.id))
}

async fn drain(db: &PgPool, worker: &Worker, ours: Arc<HashSet<Uuid>>) -> anyhow::Result<()> {
    // The serving worker uses one dispatcher. Limit concurrent jobs to
    // SLOTS executions. A refused claim is retried, never fatal.
    use tricktic_memory::memory::jobs::Error;
    let slots: usize = env::var("MEMORY_REPLAY_SLOTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2);
    ensure!((1..=16).contains(&slots), "invalid replay concurrency");
    let ids: Vec<Uuid> = ours.iter().copied().collect();
    let mut active = tokio::task::JoinSet::new();
    let mut transient = 0;
    loop {
        if active.len() < slots {
            match worker.claim().await {
                Ok(Some(claim)) => {
                    ensure!(ours.contains(&claim.id), "unrelated_job_refused");
                    let current = worker.clone();
                    active.spawn(async move { current.execute(claim).await });
                    transient = 0;
                    continue;
                }
                Ok(None) => transient = 0,
                Err(Error::Transient) if transient < 40 => {
                    transient += 1;
                }
                Err(e) => return Err(anyhow::anyhow!("scoped claim stopped: {e}")),
            }
        }
        if active.is_empty() {
            let open: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM memory_jobs WHERE id=ANY($1) AND state IN ('running','queued')",
            )
            .bind(&ids)
            .fetch_one(db)
            .await?;
            if open == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        } else {
            tokio::select! {
                result = active.join_next() => {
                    match result.unwrap()? {
                        Ok(()) | Err(Error::Transient | Error::Lease) => {},
                        Err(e) => return Err(anyhow::anyhow!("scoped execution stopped: {e}"))
                    }
                }
                _ = tokio::time::sleep(Duration::from_secs(2)), if active.len() < slots => {}
            }
        }
    }
    Ok(())
}

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() -> anyhow::Result<()> {
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(tracing_subscriber::EnvFilter::new(
            "memory_store_error=warn,memory_openai_usage=debug",
        ))
        .try_init();
    let url = env::var("REMOTE_SESSION_TEST_DATABASE_URL")?;
    ensure!(url == env::var("TRICKTIC_MEMORY_DATABASE_URL")?);
    ensure!(env::var("TRICKTIC_TEST_CONTAINER")?.starts_with("tricktic-mem-test-"));
    let db = PgPool::connect(&url)
        .await
        .map_err(|_| anyhow::anyhow!("copy_connection_failed"))?;
    let ok: bool = sqlx::query_scalar("SELECT current_database()='memory_test' AND current_user='memory_test' AND EXISTS(SELECT FROM mem202_run_attestation WHERE nonce=$1)")
        .bind(env::var("MEMORY_REPLAY_NONCE")?).fetch_one(&db).await?;
    ensure!(ok, "unattested_copy");
    let handoffs: Vec<Uuid> =
        serde_json::from_slice(&fs::read(env::var("MEMORY_REPLAY_HANDOFFS")?)?)?;
    let unique: HashSet<_> = handoffs.iter().collect();
    ensure!(!handoffs.is_empty() && handoffs.len() <= 3000 && unique.len() == handoffs.len());
    // A restored trial keeps the original submitted job IDs and checkpoints.
    // Attaching leaves their receipts and the native retry budget intact.
    let subjects: Vec<String> = handoffs.iter().map(ToString::to_string).collect();
    let existing: Vec<(String, Uuid)> = sqlx::query_as(
        "SELECT q.subject,j.id FROM memory_learning_queue q JOIN memory_jobs j
         ON j.id=q.job_id AND j.binding_id=q.binding_id AND j.kind=q.kind
         WHERE q.kind='memory.consolidate' AND q.subject=ANY($1) AND q.state='submitted'",
    )
    .bind(&subjects)
    .fetch_all(&db)
    .await?;
    let submitted_count = existing.len();
    let (attached, mut capture): (HashSet<String>, HashSet<Uuid>) = existing.into_iter().unzip();
    ensure!(
        attached.len() == submitted_count && capture.len() == submitted_count,
        "ambiguous submitted cohort"
    );
    if env::args().nth(1).as_deref() == Some("--verify-existing") {
        ensure!(
            attached.len() == handoffs.len(),
            "incomplete submitted cohort"
        );
        println!("verified {} submitted save jobs", attached.len());
        return Ok(());
    }
    let worker: Worker = Arc::new(
        tricktic_memory::memory::jobs::startup::connect_learning_with(
            &url,
            Path::new(&env::var("TRICKTIC_MEMORY_WORKER_PROFILE")?),
            true,
        )
        .await?,
    );
    for h in subjects
        .iter()
        .filter(|subject| !attached.contains(*subject))
    {
        if let Some(id) = submit(&db, &worker, "memory.consolidate", h).await? {
            capture.insert(id);
        }
    }
    println!("capture_jobs {}", capture.len());
    let capture_ids: Vec<Uuid> = capture.iter().copied().collect();
    let submitted: Vec<Uuid> = sqlx::query_scalar(
        "SELECT j.id FROM memory_learning_queue q JOIN memory_jobs j
         ON j.id=q.job_id AND j.binding_id=q.binding_id AND j.kind=q.kind
         WHERE q.kind='memory.agent_write_judge' AND q.state='submitted' AND q.subject IN
           (SELECT candidate_id FROM memory_consolidation_decisions WHERE job_id=ANY($1))",
    )
    .bind(&capture_ids)
    .fetch_all(&db)
    .await?;
    let mut judged: HashSet<Uuid> = submitted.into_iter().collect();
    // An interruption may leave a deferred judgment as the next claim.
    // Both sets belong to this exact cohort.
    capture.extend(&judged);
    drain(&db, &worker, Arc::new(capture)).await?;
    for round in 0..3 {
        let due = "kind='memory.agent_write_judge' AND state='pending'
                   AND subject IN (SELECT candidate_id FROM memory_consolidation_decisions
                                   WHERE job_id=ANY($1) AND candidate_id IS NOT NULL)";
        sqlx::query(&format!(
            "UPDATE memory_learning_queue SET available_at=clock_timestamp() WHERE {due}"
        ))
        .bind(&capture_ids)
        .execute(&db)
        .await?;
        let subjects: Vec<String> = sqlx::query_scalar(&format!(
            "SELECT subject FROM memory_learning_queue WHERE {due}"
        ))
        .bind(&capture_ids)
        .fetch_all(&db)
        .await?;
        if subjects.is_empty() {
            break;
        }
        let mut batch = HashSet::new();
        for s in subjects {
            if let Some(id) = submit(&db, &worker, "memory.agent_write_judge", &s).await? {
                batch.insert(id);
            }
        }
        println!("judge_round {round} jobs {}", batch.len());
        judged.extend(batch.iter().copied());
        drain(&db, &worker, Arc::new(batch)).await?;
    }
    let all: Vec<Uuid> = capture_ids.into_iter().chain(judged).collect();
    let states: Vec<(String, String, i64)> =
        sqlx::query_as("SELECT kind,state,count(*) FROM memory_jobs WHERE id=ANY($1) GROUP BY 1,2")
            .bind(&all)
            .fetch_all(&db)
            .await?;
    println!("job_states {states:?}");
    Ok(())
}
