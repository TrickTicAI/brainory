//! The sustained fixture's worker and fake model CLI run outside the API process.
use super::*;
use crate::memory::ports::{Model, Permit};
use std::{path::PathBuf, process::Stdio, time::Duration};
use tokio::io::{AsyncBufReadExt, BufReader};

pub(super) fn usage(pid: u32) -> Value {
    let fields = |name: &str| -> std::collections::BTreeMap<String, u64> {
        std::fs::read_to_string(format!("/proc/{pid}/{name}"))
            .expect("measured process exists")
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
    let status = fields("status");
    let io = fields("io");
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let v: Vec<_> = stat
        .rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .collect();
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
    serde_json::json!({"pid":pid,"cpu_seconds":(v[11].parse::<u64>().unwrap()+v[12].parse::<u64>().unwrap()) as f64/ticks,
        "rss_bytes":status["VmRSS"]*1024,"process_lifetime_peak_bytes":status["VmHWM"]*1024,
        "read_bytes":io["read_bytes"],"write_bytes":io["write_bytes"]})
}

fn combine(previous: &Value, current: &Value) -> Value {
    let mut result = current.clone();
    for key in ["cpu_seconds", "read_bytes", "write_bytes"] {
        result[key] = serde_json::json!(
            previous[key].as_f64().unwrap_or(0.0) + current[key].as_f64().unwrap()
        );
    }
    result["process_lifetime_peak_bytes"] = serde_json::json!(previous
        ["process_lifetime_peak_bytes"]
        .as_u64()
        .unwrap_or(0)
        .max(current["process_lifetime_peak_bytes"].as_u64().unwrap()));
    result
}

pub(super) struct Runner {
    child: tokio::process::Child,
    path: PathBuf,
    previous_worker: Value,
    previous_model: Value,
    previous_errors: u64,
}
impl Runner {
    pub(super) async fn start(f: &Fixture) -> Self {
        let path = std::env::temp_dir().join(format!("mem96-worker-{}.json", Uuid::new_v4()));
        let child = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "memory::jobs::tests::hosting_process::hosting_worker_child",
                "--exact",
                "--ignored",
                "--nocapture",
            ])
            .env("TRICKTIC_HOSTING_CHILD_DATABASE", f._scratch.url())
            .env("TRICKTIC_HOSTING_CHILD_STATS", &path)
            .env(
                "TRICKTIC_HOSTING_CHILD_ERRORS",
                path.with_extension("errors"),
            )
            .env(
                "TRICKTIC_HOSTING_CHILD_ADMISSION",
                path.with_extension("admission"),
            )
            .stdout(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut result = Self {
            child,
            path,
            previous_worker: Value::Null,
            previous_model: Value::Null,
            previous_errors: 0,
        };
        tokio::time::timeout(Duration::from_secs(15), async {
            while !result.path.exists() {
                assert!(
                    result.child.try_wait().unwrap().is_none(),
                    "worker child failed at startup"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        result
    }
    pub(super) fn sample(&mut self) -> (Value, Value, u64) {
        assert!(
            self.child.try_wait().unwrap().is_none(),
            "worker child exited unexpectedly"
        );
        let stats: Value = serde_json::from_slice(&std::fs::read(&self.path).unwrap()).unwrap();
        let mut worker_usage = combine(&self.previous_worker, &usage(self.child.id().unwrap()));
        worker_usage["pool_size"] = stats["pool_size"].clone();
        worker_usage["pool_idle"] = stats["pool_idle"].clone();
        let (calls, wait_us) = self.provider_totals();
        worker_usage["provider_calls"] = serde_json::json!(calls);
        worker_usage["provider_wait_us"] = serde_json::json!(wait_us);
        let (retries, retry_wait_us) = self.admission_totals();
        worker_usage["commit_admission_retries"] = serde_json::json!(retries);
        worker_usage["commit_admission_wait_us"] = serde_json::json!(retry_wait_us);
        (
            worker_usage,
            combine(
                &self.previous_model,
                &usage(stats["model_pid"].as_u64().unwrap() as u32),
            ),
            self.error_count(),
        )
    }
    fn provider_totals(&self) -> (u64, u64) {
        let text = match std::fs::read_to_string(self.path.with_extension("provider")) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => panic!("fixture provider journal: {e}"),
        };
        let calls = text.lines().filter(|line| *line == "call").count() as u64;
        let wait_us: u64 = text
            .lines()
            .filter_map(|line| line.strip_prefix("wait "))
            .map(|n| n.parse::<u64>().unwrap())
            .sum();
        (
            self.previous_worker["provider_calls"].as_u64().unwrap_or(0) + calls,
            self.previous_worker["provider_wait_us"]
                .as_u64()
                .unwrap_or(0)
                + wait_us,
        )
    }
    fn admission_totals(&self) -> (u64, u64) {
        let text = match std::fs::read_to_string(self.path.with_extension("admission")) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => panic!("fixture admission journal: {e}"),
        };
        let waits: Vec<u64> = text.lines().map(|n| n.parse().unwrap()).collect();
        (
            self.previous_worker["commit_admission_retries"]
                .as_u64()
                .unwrap_or(0)
                + waits.len() as u64,
            self.previous_worker["commit_admission_wait_us"]
                .as_u64()
                .unwrap_or(0)
                + waits.iter().sum::<u64>(),
        )
    }
    fn error_count(&self) -> u64 {
        self.previous_errors
            + match std::fs::read(self.path.with_extension("errors")) {
                Ok(bytes) => bytes.iter().filter(|b| **b == b'\n').count() as u64,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
                Err(e) => panic!("fixture error journal: {e}"),
            }
    }
    pub(super) async fn crash_restart(&mut self, f: &Fixture) {
        let (mut worker, model, _) = self.sample();
        self.child.kill().await.unwrap();
        self.child.wait().await.unwrap();
        let errors = self.error_count();
        let (calls, wait_us) = self.provider_totals();
        worker["provider_calls"] = serde_json::json!(calls);
        worker["provider_wait_us"] = serde_json::json!(wait_us);
        let (retries, retry_wait_us) = self.admission_totals();
        worker["commit_admission_retries"] = serde_json::json!(retries);
        worker["commit_admission_wait_us"] = serde_json::json!(retry_wait_us);
        tokio::time::sleep(Duration::from_secs(2)).await;
        let mut next = Self::start(f).await;
        next.previous_worker = worker;
        next.previous_model = model;
        next.previous_errors = errors;
        *self = next;
    }
    pub(super) async fn stop(&mut self) {
        self.child.kill().await.unwrap();
        self.child.wait().await.unwrap();
    }
}
impl Drop for Runner {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_file(self.path.with_extension("tmp"));
        let _ = std::fs::remove_file(self.path.with_extension("errors"));
        let _ = std::fs::remove_file(self.path.with_extension("provider"));
        let _ = std::fs::remove_file(self.path.with_extension("admission"));
    }
}

struct CliModel {
    client: reqwest::Client,
    url: String,
    journal: PathBuf,
}
impl CliModel {
    fn record(&self, event: &str) {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.journal)
            .unwrap()
            .write_all(event.as_bytes())
            .unwrap();
    }
}
#[async_trait::async_trait]
impl Model for CliModel {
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
        input: &Value,
    ) -> std::result::Result<Value, Failure> {
        self.record("call\n");
        let started = std::time::Instant::now();
        let result = async {
            let response = self
                .client
                .post(&self.url)
                .json(input)
                .send()
                .await
                .map_err(|_| Failure::Transient)?;
            if !response.status().is_success() {
                return Err(Failure::Transient);
            }
            let result: Value = response.json().await.map_err(|_| Failure::InvalidOutput)?;
            Ok(result["output"].clone())
        }
        .await;
        self.record(&format!("wait {}\n", started.elapsed().as_micros()));
        result
    }
}
struct CliJob(CliModel);
#[async_trait::async_trait]
impl Handler for CliJob {
    async fn execute(&self, ctx: &Context, payload: &Value) -> std::result::Result<Step, Failure> {
        Ok(Step {
            done: true,
            result: ctx.model(&self.0, "distill", payload).await?,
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "internal child of the admitted sustained hosting fixture"]
async fn hosting_worker_child() {
    let Ok(database) = std::env::var("TRICKTIC_HOSTING_CHILD_DATABASE") else {
        return;
    };
    let path = PathBuf::from(std::env::var("TRICKTIC_HOSTING_CHILD_STATS").unwrap());
    let pool = startup::connect_pool(&database).await.unwrap();
    // Parent fixture owns the disposable database; refuse unattested servers.
    let expected = std::env::var("TRICKTIC_TEST_CONTAINER").unwrap();
    let actual: String = sqlx::query_scalar("SELECT current_setting('tricktic.scratch_container')")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(actual, expected);
    let mut cli = tokio::process::Command::new("/usr/bin/python3")
        .args([
            "-I",
            "-u",
            "-c",
            include_str!("../../../../../../scripts/dev/memory-evaluation/fake_model_cli.py"),
        ])
        .env_clear()
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let model_pid = cli.id().unwrap();
    let mut line = String::new();
    BufReader::new(cli.stdout.take().unwrap())
        .read_line(&mut line)
        .await
        .unwrap();
    let port: u16 = line.trim().parse().unwrap();
    let model = CliModel {
        client: reqwest::Client::builder().no_proxy().build().unwrap(),
        url: format!("http://127.0.0.1:{port}/"),
        journal: path.with_extension("provider"),
    };
    let worker = worker(pool.clone(), Arc::new(CliJob(model)));
    let stats = Arc::new(startup::runner::Stats::default());
    let mut runner = tokio::spawn(startup::runner::run(
        worker,
        startup::runner::Mode::Shared,
        stats.clone(),
    ));
    loop {
        let sample = serde_json::json!({"model_pid":model_pid,"pool_size":pool.size(),"pool_idle":pool.num_idle()});
        let temporary = path.with_extension("tmp");
        std::fs::write(&temporary, serde_json::to_vec(&sample).unwrap()).unwrap();
        std::fs::rename(temporary, &path).unwrap();
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(100)) => {},
            result = &mut runner => panic!("worker runner ended: {result:?}"),
        }
    }
}
