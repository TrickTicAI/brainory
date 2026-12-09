//! One bounded claim coordinator; the database still owns global admission.
use super::super::{Error, Result, Worker};
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::task::JoinSet;

const POLL: Duration = Duration::from_millis(500);
const SLOTS: usize = 4;

#[derive(Clone, Copy)]
pub(in crate::memory::jobs) enum Mode {
    Independent,
    Shared,
}
impl Mode {
    pub(super) fn configured() -> Self {
        if std::env::var("TRICKTIC_MEMORY_JOB_DISPATCH").as_deref() == Ok("independent") {
            Self::Independent
        } else {
            Self::Shared
        }
    }
    #[cfg(test)]
    pub(in crate::memory::jobs) fn label(self) -> &'static str {
        match self {
            Self::Independent => "independent",
            Self::Shared => "shared",
        }
    }
}

#[derive(Default)]
pub(in crate::memory::jobs) struct Stats {
    polls: AtomicU64,
    steps: AtomicU64,
    errors: AtomicU64,
}
impl Stats {
    pub(in crate::memory::jobs) fn snapshot(&self) -> [u64; 3] {
        [&self.polls, &self.steps, &self.errors].map(|v| v.load(Ordering::Relaxed))
    }
    fn outcome(&self, result: Result<()>) {
        if result.is_ok() {
            self.steps.fetch_add(1, Ordering::Relaxed);
        } else {
            self.errors.fetch_add(1, Ordering::Relaxed);
            #[cfg(test)]
            if let Ok(path) = std::env::var("TRICKTIC_HOSTING_CHILD_ERRORS") {
                use std::io::Write;
                // Durable aggregate error count survives a deliberate SIGKILL.
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .expect("fixture error journal")
                    .write_all(b"error\n")
                    .expect("fixture error count");
            }
        }
    }
}

pub(in crate::memory::jobs) async fn run(
    worker: Worker,
    mode: Mode,
    stats: Arc<Stats>,
) -> Result<()> {
    let mut active = JoinSet::new();
    if matches!(mode, Mode::Independent) {
        // Exact previous topology/cadence, retained as an operator rollback.
        for _ in 0..SLOTS {
            let (w, stats) = (worker.clone(), stats.clone());
            active.spawn(async move {
                loop {
                    stats.polls.fetch_add(1, Ordering::Relaxed);
                    match w.run_one().await {
                        Ok(true) => stats.outcome(Ok(())),
                        result => {
                            if result.is_err() {
                                stats.outcome(Err(Error::Unavailable));
                            }
                            tokio::time::sleep(POLL).await;
                        }
                    }
                }
            });
        }
        let _ = active.join_next().await;
        return Err(Error::Unavailable);
    }
    loop {
        if active.len() < SLOTS {
            stats.polls.fetch_add(1, Ordering::Relaxed);
            match worker.claim().await {
                Ok(Some(claim)) => {
                    let w = worker.clone();
                    active.spawn(async move { w.execute(claim).await });
                    continue;
                }
                Ok(None) => {}
                Err(error) => stats.outcome(Err(error)),
            }
        }
        if active.is_empty() {
            tokio::time::sleep(POLL).await;
        } else {
            tokio::select! {
                result=active.join_next()=> {
                    stats.outcome(result.ok_or(Error::Unavailable)?.map_err(|_|Error::Unavailable)?);
                },
                // Empty capacity checks keep the same maximum idle interval.
                // Full slots wait for completion instead of polling needlessly.
                _=tokio::time::sleep(POLL), if active.len()<SLOTS=>{},
            }
        }
    }
    // Dropping the JoinSet on shutdown cancels its bounded in-flight work;
    // durable leases/effects, never this task's counters, govern recovery.
}
