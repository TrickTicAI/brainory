//! EX-294: statement counts that must not grow, and the processes that
//! `scripts/dev/speed/measure.py` measures. See `docs/ops/speed/README.md`.
#[path = "speed_limits/processes.rs"]
mod processes;

/// Not a test: one measured process, started by `scripts/dev/speed/`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "started by scripts/dev/speed/measure.py"]
async fn measured_process() {
    if std::env::var_os("SPEED_ROLE").is_some() {
        processes::run().await.expect("measured process");
    }
}
