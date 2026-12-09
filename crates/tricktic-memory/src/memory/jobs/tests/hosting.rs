//! Aggregate-only opt-in hosting A/B profile on real disposable worker/recall paths.
use super::*;
#[path = "hosting_plan.rs"]
mod plan;
use crate::memory::{
    ports::{Model, Permit},
    retrieval::Retrieval,
};
use memory_protocol::memory::retrieval::{Budget, Recall};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};

struct FakeModel {
    mode: AtomicUsize,
    calls: AtomicU64,
    wait_us: AtomicU64,
}
#[async_trait::async_trait]
impl Model for FakeModel {
    fn cloud(&self) -> bool {
        false
    }
    fn timeout(&self) -> Duration {
        Duration::from_secs(10)
    }
    async fn call(
        &self,
        _: &Permit<'_>,
        _: &str,
        _: &Value,
    ) -> std::result::Result<Value, Failure> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let started = Instant::now();
        tokio::time::sleep(Duration::from_millis(20)).await;
        self.wait_us
            .fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        match self.mode.load(Ordering::Relaxed) {
            1 => Err(Failure::Transient),
            2 => Err(Failure::Quota),
            3 => std::future::pending().await,
            _ => Ok(Value::Null),
        }
    }
}
struct ModelJob(Arc<FakeModel>);
#[async_trait::async_trait]
impl Handler for ModelJob {
    async fn execute(&self, ctx: &Context, payload: &Value) -> std::result::Result<Step, Failure> {
        Ok(Step {
            done: true,
            result: ctx.model(self.0.as_ref(), "distill", payload).await?,
        })
    }
    async fn commit(
        &self,
        _: &mut Transaction<'static, Postgres>,
        _: &Reference,
        _: &Value,
    ) -> Result<()> {
        Ok(())
    }
}
async fn model(f: &Fixture) -> (Worker, Arc<FakeModel>) {
    sqlx::query("INSERT INTO memory_job_egress(binding_id,model_allowed,cloud_allowed) VALUES($1,true,false)")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    let model = Arc::new(FakeModel {
        mode: 0.into(),
        calls: 0.into(),
        wait_us: 0.into(),
    });
    (
        worker(
            startup::connect_pool(f._scratch.url()).await.unwrap(),
            Arc::new(ModelJob(model.clone())),
        ),
        model,
    )
}
fn submission(f: &Fixture) -> Submission {
    let mut s = request(f);
    s.reference.egress_revision = 1;
    s
}
fn percentile(values: &mut [f64], percentile: f64) -> Option<f64> {
    values.sort_by(f64::total_cmp);
    if values.is_empty() {
        None
    } else {
        Some(
            values[((values.len() as f64 * percentile).ceil() as usize)
                .saturating_sub(1)
                .min(values.len() - 1)],
        )
    }
}
fn process_usage() -> Value {
    let fields = |path: &str| -> std::collections::BTreeMap<String, u64> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| {
                let mut v = line.split_whitespace();
                Some((
                    v.next()?.trim_end_matches(':').to_owned(),
                    v.next()?.parse().ok()?,
                ))
            })
            .collect()
    };
    let status = fields("/proc/self/status");
    let io = fields("/proc/self/io");
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
    let v: Vec<_> = stat
        .rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .collect();
    // Linux sysconf is read-only and has no pointer arguments.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
    serde_json::json!({"cpu_seconds": (v[11].parse::<u64>().unwrap()+v[12].parse::<u64>().unwrap()) as f64/ticks,
        "rss_bytes":status.get("VmRSS").map(|n|n*1024), "process_lifetime_peak_bytes":status.get("VmHWM").map(|n|n*1024),
        "read_bytes":io.get("read_bytes"),"write_bytes":io.get("write_bytes")})
}
fn postgres_usage() -> Value {
    // ScratchDatabase has already attested this wrapper's server identity.
    // Read only numeric counters inside that exact disposable container.
    let container = std::env::var("TRICKTIC_TEST_CONTAINER").unwrap();
    let suffix = container.strip_prefix("tricktic-mem-test-").unwrap();
    assert_eq!(suffix.len(), 16);
    assert!(suffix.bytes().all(|v| v.is_ascii_hexdigit()));
    let output = std::process::Command::new("docker")
        .args([
            "exec",
            &container,
            "cat",
            "/sys/fs/cgroup/cpu.stat",
            "/sys/fs/cgroup/memory.peak",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "disposable resource counters unavailable"
    );
    let text = String::from_utf8(output.stdout).unwrap();
    let cpu = text
        .lines()
        .find_map(|line| line.strip_prefix("usage_usec "))
        .unwrap()
        .parse::<u64>()
        .unwrap();
    let peak = text.lines().last().unwrap().parse::<u64>().unwrap();
    serde_json::json!({"cpu_seconds":cpu as f64/1e6,"container_lifetime_peak_bytes":peak})
}
async fn corpus(f: &Fixture, count: usize) -> usize {
    let items: Vec<_> = (1..count)
        .map(|n| {
            let mut record = f.record.clone();
            record.id = format!("hosting-fixture-{n}");
            record.lineage_id = Uuid::new_v4();
            let mut v = version(record);
            v.sources[0].id = format!("hosting-source-{n}");
            v
        })
        .collect();
    // Fixture import pages hold at most 200 items.
    for page in items.chunks(200) {
        f.store
            .import_fixture(
                &f.scope,
                &f.fence,
                FixturePage {
                    schema: FIXTURE_SCHEMA.into(),
                    source_revision: SOURCE_REVISION.into(),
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
    items.len()
}
async fn profile(name: &str, agents: usize, jobs: usize, mode: startup::runner::Mode) -> Value {
    let f = fixture().await;
    corpus(&f, 128).await;
    let (w, model) = model(&f).await;
    // Separate API and worker pools, as in deployment. Never decrease provider headroom.
    let api = crate::db::connect_url(f._scratch.url()).await.unwrap();
    let store = ItemStore::new(api.clone(), AuthoritySelection::OwnedFixture);
    let stop = Arc::new(AtomicBool::new(false));
    let stats = Arc::new(startup::runner::Stats::default());
    let before = process_usage();
    let postgres_before = postgres_usage();
    let size_before: i64 = sqlx::query_scalar("SELECT pg_database_size(current_database())")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    let start = Instant::now();
    let queue_peak = Arc::new(Mutex::new((0_i64, 0_i64, 0_f64)));
    let monitor = {
        let (pool, stop, peak) = (f.pool.clone(), stop.clone(), queue_peak.clone());
        tokio::spawn(async move {
            while !stop.load(Ordering::Relaxed) {
                let (pending, running, age): (i64,i64,f64) = sqlx::query_as("SELECT count(*) FILTER(WHERE state='queued'),count(*) FILTER(WHERE state='running'),coalesce(max(extract(epoch FROM clock_timestamp()-created_at)::float8),0) FROM memory_jobs WHERE state IN ('queued','running')")
                    .fetch_one(&pool).await.unwrap();
                {
                    let mut p = peak.lock().unwrap();
                    *p = (p.0.max(pending), p.1.max(running), p.2.max(age));
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        })
    };
    let job_loop = tokio::spawn(startup::runner::run(w.clone(), mode, stats.clone()));
    if name == "burst" {
        tokio::time::sleep(Duration::from_secs(4)).await;
    }
    for _ in 0..jobs {
        w.submit(submission(&f)).await.unwrap();
    }
    let latencies = Arc::new(Mutex::new(Vec::new()));
    let mut readers = tokio::task::JoinSet::new();
    let reads_started = Instant::now();
    for _ in 0..agents {
        let (scope, fence, store, latencies) = (
            f.scope.clone(),
            f.fence.clone(),
            store.clone(),
            latencies.clone(),
        );
        readers.spawn(async move {
            let retrieval = Retrieval {
                store,
                provider: None,
            };
            // Fixed requested concurrency and operation count. No provider network calls.
            for _ in 0..32 {
                let t = Instant::now();
                retrieval
                    .recall(
                        &scope,
                        &fence,
                        Recall {
                            query: "synthetic".into(),
                            budget: Budget {
                                max_items: Some(4),
                                max_tokens: Some(1000),
                                ..Default::default()
                            },
                            ..Default::default()
                        },
                        false,
                    )
                    .await
                    .unwrap();
                latencies
                    .lock()
                    .unwrap()
                    .push(t.elapsed().as_secs_f64() * 1000.0);
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
    }
    while let Some(r) = readers.join_next().await {
        r.unwrap();
    }
    let read_seconds = reads_started.elapsed().as_secs_f64();
    // Equal minimum window makes idle polling rates comparable, including burst wake-up.
    tokio::time::sleep(Duration::from_secs(12).saturating_sub(start.elapsed())).await;
    // Twelve seconds is a minimum measurement window, not a queue deadline.
    // Record the old stop point, then require actual completion within a bounded
    // drain. Neither terminal failures nor missing jobs can pass this check.
    let at_minimum: Vec<(String, Option<String>, i32, i64)> = sqlx::query_as(
        "SELECT state,reason,attempts,count(*) FROM memory_jobs GROUP BY state,reason,attempts ORDER BY state,reason,attempts")
        .fetch_all(&f.pool).await.unwrap();
    println!(
        "HOSTING_PROFILE_DRAIN {}",
        serde_json::json!({
        "profile":name,"dispatch":mode.label(),"elapsed_seconds":start.elapsed().as_secs_f64(),
        "states_at_minimum":at_minimum,"run_steps":stats.snapshot()[1],"scheduler_errors":stats.snapshot()[2]})
    );
    let drain_started = Instant::now();
    loop {
        let pending: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM memory_jobs WHERE state IN ('queued','running')",
        )
        .fetch_one(&f.pool)
        .await
        .unwrap();
        if pending == 0 || drain_started.elapsed() >= Duration::from_secs(120) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let drain_seconds = drain_started.elapsed().as_secs_f64();
    let oldest: Option<f64> = sqlx::query_scalar("SELECT max(extract(epoch FROM clock_timestamp()-created_at)::float8) FROM memory_jobs WHERE state IN ('queued','running')")
        .fetch_one(&f.pool).await.unwrap();
    let states: Vec<(String, i64)> =
        sqlx::query_as("SELECT state,count(*) FROM memory_jobs GROUP BY state")
            .fetch_all(&f.pool)
            .await
            .unwrap();
    assert!(
        states.iter().all(|(state, _)| state == "succeeded")
            && states.iter().map(|(_, count)| count).sum::<i64>() == jobs as i64,
        "profile must drain every admitted job: {name}/{} {states:?}",
        mode.label()
    );
    let completed: i64 = states.iter().map(|(_, count)| count).sum();
    let acknowledged: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_job_effects WHERE state='acknowledged'")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(
        acknowledged, completed,
        "every completed job acknowledges one effect"
    );
    let elapsed = start.elapsed().as_secs_f64();
    stop.store(true, Ordering::Relaxed);
    job_loop.abort();
    assert!(job_loop.await.unwrap_err().is_cancelled());
    assert_eq!(
        stats.snapshot()[2],
        0,
        "profile must not hide scheduler errors"
    );
    monitor.await.unwrap();
    let after = process_usage();
    let postgres_after = postgres_usage();
    let size_after: i64 = sqlx::query_scalar("SELECT pg_database_size(current_database())")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    let output = {
        let mut samples = latencies.lock().unwrap();
        let n = samples.len();
        serde_json::json!({"profile":name,"dispatch":mode.label(),"agents":agents,"corpus_items":128,"jobs":jobs,
        "seconds":elapsed,"recalls":n,"recall_p50_ms":percentile(&mut samples,0.50),"recall_p95_ms":percentile(&mut samples,0.95),
        "recall_p99_ms":percentile(&mut samples,0.99),"recalls_per_second":if n==0 {None} else {Some(n as f64/read_seconds)}, "recall_active_seconds":read_seconds,
        "claim_attempts":stats.snapshot()[0],"jobs_completed":completed,"completed_run_steps":stats.snapshot()[1],
        "effects_acknowledged":acknowledged,"states_at_minimum":at_minimum,"drain_seconds_after_minimum":drain_seconds,
        "remaining_queue_oldest_seconds":oldest,"provider_calls":model.calls.load(Ordering::Relaxed),
        "queue_sampled_peak":*queue_peak.lock().unwrap(),"queue_sample_interval_ms":500,
        "fake_inference_wait_seconds":model.wait_us.load(Ordering::Relaxed) as f64/1e6,
        "process_before":before,"process_after":after,"database_growth_bytes":size_after-size_before,
        "postgres_before":postgres_before,"postgres_after":postgres_after,
        "limitations":["128 invented items; no remote inference or CLI children", "CPU and I/O combine test harness, API and worker; PostgreSQL separate", "Peak is process-lifetime HWM; queue peaks sampled at 500ms, final null age means empty", "12-second minimum window is not personal-host steady state"]})
    };
    plan::profile_timing(&f, name, mode.label()).await;
    api.close().await;
    output
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "opt-in measured disposable hosting A/B; run through admission"]
async fn hosting_profiles() {
    let mut rows = Vec::new();
    use startup::runner::Mode::{Independent, Shared};
    let modes = if std::env::var("TRICKTIC_HOSTING_REVERSE").as_deref() == Ok("1") {
        [Shared, Independent]
    } else {
        [Independent, Shared]
    };
    for (name, agents, jobs) in [
        ("idle", 0, 0),
        ("normal", 2, 8),
        ("many-agent", 16, 32),
        ("burst", 8, 64),
        ("catch-up", 4, 128),
    ] {
        for mode in modes {
            rows.push(profile(name, agents, jobs, mode).await);
        }
    }
    println!(
        "HOSTING_PROFILE {}",
        serde_json::json!({"format_version":2,"component":"hosting","run_id":Uuid::new_v4(),
        "model_version":"fake-20ms-v1","prompt_rubric_version":"none","rows":rows})
    );
}

#[tokio::test]
async fn hosting_outage_quota_cancel_and_restart_preserve_accounting() {
    let f = fixture().await;
    let (w, model) = model(&f).await;
    let api = crate::db::connect_url(f._scratch.url()).await.unwrap();
    let mut readers = tokio::task::JoinSet::new();
    for _ in 0..4 {
        let (scope, fence, store) = (
            f.scope.clone(),
            f.fence.clone(),
            ItemStore::new(api.clone(), AuthoritySelection::OwnedFixture),
        );
        readers.spawn(async move {
            let retrieval = Retrieval {
                store,
                provider: None,
            };
            for _ in 0..32 {
                tokio::time::timeout(
                    Duration::from_secs(4),
                    retrieval.recall(
                        &scope,
                        &fence,
                        Recall {
                            query: "synthetic".into(),
                            budget: Budget {
                                max_items: Some(4),
                                max_tokens: Some(1000),
                                ..Default::default()
                            },
                            ..Default::default()
                        },
                        false,
                    ),
                )
                .await
                .unwrap()
                .unwrap();
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
    }
    for _ in 0..16 {
        w.submit(submission(&f)).await.unwrap();
    }
    model.mode.store(2, Ordering::Relaxed);
    // Quota pause retains work without consuming a work attempt.
    for _ in 0..4 {
        w.run_one().await.unwrap();
    }
    let paused: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_jobs WHERE reason='quota' AND attempts=0 AND available_at>clock_timestamp()+interval '50 seconds'")
        .fetch_one(&f.pool).await.unwrap();
    assert_eq!(paused, 4);
    model.mode.store(1, Ordering::Relaxed);
    for _ in 0..4 {
        w.run_one().await.unwrap();
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM memory_jobs WHERE reason='transient' AND attempts=1"
        )
        .fetch_one(&f.pool)
        .await
        .unwrap(),
        4
    );
    let c = w.claim().await.unwrap().unwrap();
    let cancelled = w.status(&f.scope, &f.fence, c.id).await.unwrap();
    w.cancel(&f.scope, &f.fence, c.id, cancelled.revision)
        .await
        .unwrap();
    assert!(w.execute(c).await.is_err());
    let stale = w.claim().await.unwrap().unwrap();
    sqlx::query(
        "UPDATE memory_jobs SET lease_until=clock_timestamp()-interval '1 second' WHERE id=$1",
    )
    .bind(stale.id)
    .execute(&f.pool)
    .await
    .unwrap();
    assert!(w.execute(stale).await.is_err());
    model.mode.store(0, Ordering::Relaxed);
    let restarted = worker(f.pool.clone(), Arc::new(ModelJob(model.clone())));
    // Simulate elapsed durable retry deadlines, not a production retry override.
    if let Some(claim) = restarted.claim().await.unwrap() {
        restarted.execute(claim).await.unwrap();
    }
    sqlx::query("UPDATE memory_jobs SET available_at=clock_timestamp() WHERE state='queued'")
        .execute(&f.pool)
        .await
        .unwrap();
    drain(restarted, &f.pool).await;
    let counts: Vec<(String, i64)> =
        sqlx::query_as("SELECT state,count(*) FROM memory_jobs GROUP BY state ORDER BY state")
            .fetch_all(&f.pool)
            .await
            .unwrap();
    assert_eq!(
        counts,
        vec![("cancelled".into(), 1), ("succeeded".into(), 15)]
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM memory_job_effects WHERE state='acknowledged'"
        )
        .fetch_one(&f.pool)
        .await
        .unwrap(),
        15
    );
    while let Some(r) = readers.join_next().await {
        r.unwrap();
    }
    api.close().await;
}

#[tokio::test]
async fn hosting_contention_and_limit_changes_leave_interactive_capacity() {
    let f = fixture().await;
    let (w, _) = model(&f).await;
    for _ in 0..24 {
        w.submit(submission(&f)).await.unwrap();
    }
    // Hold the scheduler's global control row, not a source/recall lock.
    let mut blocker = f.pool.begin().await.unwrap();
    sqlx::query("SELECT concurrency FROM memory_job_limits WHERE singleton FOR UPDATE")
        .execute(&mut *blocker)
        .await
        .unwrap();
    let api = crate::db::connect_url(f._scratch.url()).await.unwrap();
    let mut readers = tokio::task::JoinSet::new();
    for _ in 0..4 {
        let (scope, fence, store) = (
            f.scope.clone(),
            f.fence.clone(),
            ItemStore::new(api.clone(), AuthoritySelection::OwnedFixture),
        );
        readers.spawn(async move {
            let retrieval = Retrieval {
                store,
                provider: None,
            };
            for _ in 0..16 {
                tokio::time::timeout(
                    Duration::from_secs(4),
                    retrieval.recall(
                        &scope,
                        &fence,
                        Recall {
                            query: "synthetic".into(),
                            budget: Budget {
                                max_items: Some(4),
                                max_tokens: Some(1000),
                                ..Default::default()
                            },
                            ..Default::default()
                        },
                        false,
                    ),
                )
                .await
                .unwrap()
                .unwrap();
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
    }
    assert!(tokio::time::timeout(Duration::from_secs(3), w.run_one())
        .await
        .unwrap()
        .is_err());
    blocker.rollback().await.unwrap();
    // Lowering an operator limit constrains new admissions without cancelling work.
    sqlx::query("UPDATE memory_job_limits SET concurrency=1")
        .execute(&f.pool)
        .await
        .unwrap();
    let c = w.claim().await.unwrap().unwrap();
    assert!(w.claim().await.unwrap().is_none());
    w.execute(c).await.unwrap();
    sqlx::query("UPDATE memory_job_limits SET concurrency=4")
        .execute(&f.pool)
        .await
        .unwrap();
    drain(w, &f.pool).await;
    while let Some(r) = readers.join_next().await {
        r.unwrap();
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM memory_jobs WHERE state='succeeded'")
            .fetch_one(&f.pool)
            .await
            .unwrap(),
        24
    );
    api.close().await;
}

async fn drain(worker: Worker, pool: &PgPool) {
    let stats = Arc::new(startup::runner::Stats::default());
    let task = tokio::spawn(startup::runner::run(
        worker,
        startup::runner::Mode::Shared,
        stats.clone(),
    ));
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let pending: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM memory_jobs WHERE state IN ('queued','running')",
            )
            .fetch_one(pool)
            .await
            .unwrap();
            if pending == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(stats.snapshot()[2], 0);
}

#[tokio::test]
async fn hosting_dispatch_shutdown_keeps_claims_recoverable_and_slots_bounded() {
    let f = fixture().await;
    let (w, model) = model(&f).await;
    model.mode.store(3, Ordering::Relaxed);
    for _ in 0..16 {
        w.submit(submission(&f)).await.unwrap();
    }
    let task = tokio::spawn(startup::runner::run(
        w.clone(),
        startup::runner::Mode::Shared,
        Arc::default(),
    ));
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let running: i64 =
                sqlx::query_scalar("SELECT count(*) FROM memory_jobs WHERE state='running'")
                    .fetch_one(&f.pool)
                    .await
                    .unwrap();
            assert!(running <= 4);
            if running == 4 && model.calls.load(Ordering::Relaxed) == 4 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM memory_jobs WHERE state='succeeded'")
            .fetch_one(&f.pool)
            .await
            .unwrap(),
        0
    );
    // Model downtime until the existing durable leases/deadlines have expired.
    sqlx::query("UPDATE memory_jobs SET lease_until=clock_timestamp()-interval '1 second' WHERE state='running'").execute(&f.pool).await.unwrap();
    model.mode.store(0, Ordering::Relaxed);
    if let Some(c) = w.claim().await.unwrap() {
        w.execute(c).await.unwrap();
    }
    sqlx::query("UPDATE memory_jobs SET available_at=clock_timestamp() WHERE state='queued'")
        .execute(&f.pool)
        .await
        .unwrap();
    drain(w, &f.pool).await;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM memory_jobs WHERE state='succeeded'")
            .fetch_one(&f.pool)
            .await
            .unwrap(),
        16
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM memory_job_effects WHERE state='acknowledged'"
        )
        .fetch_one(&f.pool)
        .await
        .unwrap(),
        16
    );
}

fn setting(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .map(|v| v.parse().expect("numeric hosting setting"))
        .unwrap_or(default)
}

/// Counts one failed operation by error variant in its window; never its text.
fn tally(
    errors: &Mutex<Vec<std::collections::BTreeMap<String, u64>>>,
    i: usize,
    operation: &str,
    error: &impl std::fmt::Debug,
) {
    let variant = format!("{error:?}");
    let variant = variant
        .split(|c: char| !c.is_ascii_alphanumeric())
        .next()
        .unwrap_or("other");
    if let Some(slot) = errors.lock().unwrap().get_mut(i) {
        *slot.entry(format!("{operation}_{variant}")).or_default() += 1;
    }
}

/// EX-95 sustained concurrent-agent, burst and worker-crash recovery profile.
/// Content-free aggregates per window; EX-94's `hosting_profiles` stays unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "opt-in measured disposable sustained hosting profile; run through admission"]
async fn hosting_sustained() {
    let seconds = setting("TRICKTIC_HOSTING_SECONDS", 600);
    let window = setting("TRICKTIC_HOSTING_WINDOW_SECONDS", 30);
    let items = setting("TRICKTIC_HOSTING_CORPUS", 2000) as usize;
    let agents = setting("TRICKTIC_HOSTING_AGENTS", 8) as usize;
    let arrivals = setting("TRICKTIC_HOSTING_JOBS_PER_MINUTE", 120);
    let burst = setting("TRICKTIC_HOSTING_BURST_JOBS", 256);
    let f = fixture().await;
    let corpus_started = Instant::now();
    let items = corpus(&f, items + 1).await;
    let corpus_seconds = corpus_started.elapsed().as_secs_f64();
    let (w, _) = model(&f).await;
    let api = crate::db::connect_url(f._scratch.url()).await.unwrap();
    let store = ItemStore::new(api.clone(), AuthoritySelection::OwnedFixture);
    let size_before: i64 = sqlx::query_scalar("SELECT pg_database_size(current_database())")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    let start = Instant::now();
    let windows = (seconds / window) as usize;
    let latencies = Arc::new(Mutex::new(vec![Vec::<f64>::new(); windows + 64]));
    // Failed recalls and refused submissions are results, not harness faults.
    let errors = Arc::new(Mutex::new(vec![
        std::collections::BTreeMap::<String, u64>::new();
        windows + 64
    ]));
    let stop = Arc::new(AtomicBool::new(false));
    let mut readers = tokio::task::JoinSet::new();
    for agent in 0..agents {
        let (scope, fence, store, latencies, errors, stop) = (
            f.scope.clone(),
            f.fence.clone(),
            store.clone(),
            latencies.clone(),
            errors.clone(),
            stop.clone(),
        );
        readers.spawn(async move {
            let retrieval = Retrieval {
                store,
                provider: None,
            };
            let mut n = 0_u64;
            while !stop.load(Ordering::Relaxed) {
                let t = Instant::now();
                let result = retrieval
                    .recall(
                        &scope,
                        &fence,
                        Recall {
                            query: format!("synthetic agent {agent} task {}", n % 7),
                            budget: Budget {
                                max_items: Some(4),
                                max_tokens: Some(1000),
                                ..Default::default()
                            },
                            ..Default::default()
                        },
                        false,
                    )
                    .await;
                let i = (start.elapsed().as_secs() / window) as usize;
                match result {
                    Ok(_) => {
                        if let Some(slot) = latencies.lock().unwrap().get_mut(i) {
                            slot.push(t.elapsed().as_secs_f64() * 1000.0);
                        }
                    }
                    Err(e) => tally(&errors, i, "recall", &e),
                }
                n += 1;
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        });
    }
    let submitted = Arc::new(AtomicU64::new(0));
    let arrival = {
        let (w, s, stop, submitted, errors) = (
            w.clone(),
            submission(&f),
            stop.clone(),
            submitted.clone(),
            errors.clone(),
        );
        let pause = Duration::from_secs_f64(60.0 / arrivals.max(1) as f64);
        tokio::spawn(async move {
            while !stop.load(Ordering::Relaxed) && start.elapsed().as_secs() < seconds {
                let mut s = s.clone();
                s.idempotency_key = Uuid::new_v4();
                // A refused submission is recorded and counts against progress.
                match w.submit(s).await {
                    Ok(_) => {
                        submitted.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(e) => tally(
                        &errors,
                        (start.elapsed().as_secs() / window) as usize,
                        "submit",
                        &e,
                    ),
                }
                tokio::time::sleep(pause).await;
            }
        })
    };
    let mut runner = super::hosting_process::Runner::start(&f).await;
    let mut rows = Vec::new();
    let mut previous_steps = 0;
    let (mut crashed_at, mut restarted_at, mut drained_at) = (None, None, None);
    let mut burst_at = None;
    let mut in_flight_at_crash: i64 = 0;
    let mut w_started = Instant::now();
    loop {
        if restarted_at.is_some() && drained_at.is_none() {
            let remaining = Duration::from_secs(window).saturating_sub(w_started.elapsed());
            if plan::observe_drain(remaining, || async {
                sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM memory_jobs WHERE state IN ('queued','running'))",
                )
                .fetch_one(&f.pool)
                .await
                .unwrap()
            })
            .await
            {
                drained_at = Some(start.elapsed().as_secs_f64());
            }
        }
        tokio::time::sleep(Duration::from_secs(window).saturating_sub(w_started.elapsed())).await;
        let i = rows.len();
        let elapsed = start.elapsed().as_secs_f64();
        // Burst at the end of the sustained phase, then crash the runner while
        // that work is still admitted (queued or running) and restart it.
        // Leases of interrupted jobs recover on their own configured expiry.
        if burst_at.is_none() && elapsed >= seconds as f64 {
            for _ in 0..burst {
                match w.submit(submission(&f)).await {
                    Ok(_) => {
                        submitted.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(e) => tally(&errors, i, "burst_submit", &e),
                }
            }
            burst_at = Some(start.elapsed().as_secs_f64());
            tokio::time::sleep(Duration::from_millis(200)).await;
            crashed_at = Some(start.elapsed().as_secs_f64());
            in_flight_at_crash = sqlx::query_scalar(
                "SELECT count(*) FROM memory_jobs WHERE state IN ('queued','running')",
            )
            .fetch_one(&f.pool)
            .await
            .unwrap();
            runner.crash_restart(&f).await;
            restarted_at = Some(start.elapsed().as_secs_f64());
        }
        let (queued, running, oldest): (i64, i64, Option<f64>) = sqlx::query_as("SELECT count(*) FILTER(WHERE state='queued'),count(*) FILTER(WHERE state='running'),max(extract(epoch FROM clock_timestamp()-created_at)::float8) FROM memory_jobs WHERE state IN ('queued','running')")
            .fetch_one(&f.pool).await.unwrap();
        let waits: Vec<(String, i64)> = sqlx::query_as("SELECT coalesce(wait_event_type,'none'),count(*) FROM pg_stat_activity WHERE datname=current_database() AND pid<>pg_backend_pid() GROUP BY 1 ORDER BY 1")
            .fetch_all(&f.pool).await.unwrap();
        let lock_waits: Vec<(String, i64)> = sqlx::query_as("SELECT application_name,count(*) FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock' GROUP BY application_name ORDER BY application_name")
            .fetch_all(&f.pool).await.unwrap();
        let ungranted: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_locks WHERE NOT granted")
            .fetch_one(&f.pool)
            .await
            .unwrap();
        let size: i64 = sqlx::query_scalar("SELECT pg_database_size(current_database())")
            .fetch_one(&f.pool)
            .await
            .unwrap();
        let steps: i64 =
            sqlx::query_scalar("SELECT count(*) FROM memory_jobs WHERE state='succeeded'")
                .fetch_one(&f.pool)
                .await
                .unwrap();
        let (worker_usage, model_usage, scheduler_errors) = runner.sample();
        let api_usage = process_usage();
        let mut combined_usage = api_usage.clone();
        for key in [
            "cpu_seconds",
            "rss_bytes",
            "process_lifetime_peak_bytes",
            "read_bytes",
            "write_bytes",
        ] {
            combined_usage[key] = serde_json::json!(
                api_usage[key].as_f64().unwrap()
                    + worker_usage[key].as_f64().unwrap()
                    + model_usage[key].as_f64().unwrap()
            );
        }
        let mut samples = std::mem::take(&mut latencies.lock().unwrap()[i]);
        let failures = std::mem::take(&mut errors.lock().unwrap()[i]);
        let n = samples.len();
        rows.push(serde_json::json!({"window":i,"ended_seconds":start.elapsed().as_secs_f64(),
            "phase":if crashed_at.is_some() {"recovery"} else {"sustained"},
            "recalls":n,"recall_p50_ms":percentile(&mut samples,0.50),"recall_p95_ms":percentile(&mut samples,0.95),
            "recall_p99_ms":percentile(&mut samples,0.99),"jobs_completed":steps-previous_steps,
            "jobs_submitted_total":submitted.load(Ordering::Relaxed),"queue_queued":queued,"queue_running":running,
            "queue_oldest_seconds":oldest,"pg_wait_classes":waits,"pg_ungranted_locks":ungranted,"lock_waits_by_access_purpose":lock_waits,
            "api_pool_size":api.size(),"api_pool_idle":api.num_idle(),
            "submission_pool_size":w.pool.size(),"submission_pool_idle":w.pool.num_idle(),
            "worker_pool_size":worker_usage["pool_size"],"worker_pool_idle":worker_usage["pool_idle"],
            "database_bytes":size,"errors":failures,"process":combined_usage,"postgres":postgres_usage(),
            "processes":{"api":api_usage,"worker":worker_usage,"model_cli_child":model_usage},
            "scheduler_errors":scheduler_errors}));
        previous_steps = steps;
        w_started = Instant::now();
        if restarted_at.is_some() && queued + running == 0 && drained_at.is_none() {
            drained_at = Some(start.elapsed().as_secs_f64());
        }
        if drained_at.is_some() || rows.len() >= windows + 40 {
            break;
        }
    }
    stop.store(true, Ordering::Relaxed);
    arrival.await.unwrap();
    while let Some(r) = readers.join_next().await {
        r.unwrap();
    }
    let (final_worker, _, scheduler_errors) = runner.sample();
    runner.stop().await;
    let total = submitted.load(Ordering::Relaxed) as i64;
    let states: Vec<(String, i64)> =
        sqlx::query_as("SELECT state,count(*) FROM memory_jobs GROUP BY state ORDER BY state")
            .fetch_all(&f.pool)
            .await
            .unwrap();
    let effects: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_job_effects WHERE state='acknowledged'")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let size_after: i64 = sqlx::query_scalar("SELECT pg_database_size(current_database())")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    // Print before asserting so a failed run still leaves its measurements.
    println!(
        "HOSTING_SUSTAINED {}",
        serde_json::json!({"format_version":1,"component":"hosting","profile":"sustained-burst-recovery",
        "run_id":Uuid::new_v4(),"release":env!("MEMORY_BUILD_COMMIT"),"build_dirty":env!("MEMORY_BUILD_DIRTY")=="true",
        "model_version":"fake-20ms-v1","dispatch":"shared","corpus_items":items,"corpus_import_seconds":corpus_seconds,
        "agents":agents,"agent_think_ms":250,"jobs_per_minute":arrivals,"burst_jobs":burst,"sustained_seconds":seconds,
        "window_seconds":window,"jobs_total":total,"effects_acknowledged":effects,
        "burst_at_seconds":burst_at,"crashed_at_seconds":crashed_at,"in_flight_at_crash":in_flight_at_crash,"restarted_at_seconds":restarted_at,
        "drained_at_seconds":drained_at,"process_topology":"api-worker-model-cli",
        "provider_calls":final_worker["provider_calls"],
        "fake_inference_wait_seconds":final_worker["provider_wait_us"].as_u64().unwrap() as f64/1e6,
        "legacy_exclusive_lock_control":std::env::var("TRICKTIC_HOSTING_LEGACY_STORE_LOCK").as_deref()==Ok("1"),
        "database_growth_bytes":size_after-size_before,"job_states":states,"scheduler_errors":scheduler_errors,"windows":rows,
        "limitations":["invented corpus; fake local 20ms model CLI, no remote inference", "API process also hosts the measurement harness; worker and model CLI are separate child processes", "combined process peaks sum per-role lifetime high-water marks conservatively; worker/model CPU and IO include both incarnations", "queue/lock/pool values are window-end samples; worker scheduler errors journaled before reporting", "crash kills the worker process and its model CLI; leases expire naturally"]})
    );
    // Inspect disposable timing records only after all measured readers/writers
    // stopped. This includes cache-hit delivery, absent from MEM92_PROFILE.
    if std::env::var("TRICKTIC_HOSTING_TIMING_DIAGNOSTICS").as_deref() == Ok("1") {
        let timing: Value = sqlx::query_scalar(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../scripts/dev/memory-evaluation/hosting-timing.sql"
        )))
        .bind(f.scope.binding_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        println!("HOSTING_TIMING {timing}");
        let _ = plan::explain(&f, "after_measurement").await;
    }
    assert!(
        drained_at.is_some(),
        "recovery must drain every admitted job"
    );
    assert_eq!(states, vec![("succeeded".to_owned(), total)]);
    assert_eq!(
        effects, total,
        "each admitted job has exactly one acknowledged effect"
    );
    assert_eq!(scheduler_errors, 0, "scheduler errors");
    api.close().await;
}
