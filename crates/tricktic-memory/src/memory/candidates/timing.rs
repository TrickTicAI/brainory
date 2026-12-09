//! EX-160: fixed, content-free, request-local stage timings for host writes.
//! Stages partition the write's wall time; no identifiers, keys or content.
//! The host route logs the report and returns it as a `Server-Timing` header,
//! so a slow save can be attributed without reading memory content.
use serde_json::{json, Value};
use std::{cell::RefCell, future::Future};
use tokio::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::memory) enum Stage {
    /// Grant, fence and policy checks, including the wait for the binding's
    /// exclusive write lock (writes to one binding are serialized), and an
    /// exact-id lookup.
    Admission,
    /// Receipt replay check and source admission.
    Replay,
    /// The near-duplicate scan of live memories in the binding.
    Dedupe,
    /// Validating and storing the candidate.
    Insert,
    /// The write-time gate: duplicate recheck and publication.
    Promotion,
    /// Queueing the judge (or rejecting what no judge can decide).
    JudgeQueue,
    /// The idempotency receipt and snapshot advance.
    Receipt,
    /// Transaction commit.
    Commit,
}
const NAMES: [&str; 8] = [
    "admission",
    "replay",
    "dedupe",
    "insert",
    "promotion",
    "judge_queue",
    "receipt",
    "commit",
];

struct Timeline {
    started: Instant,
    previous: Instant,
    stage: Stage,
    micros: [u64; NAMES.len()],
    replayed: bool,
}
impl Timeline {
    fn mark(&mut self, stage: Stage) {
        let now = Instant::now();
        self.micros[self.stage as usize] += now.duration_since(self.previous).as_micros() as u64;
        self.previous = now;
        self.stage = stage;
    }
    fn report(&mut self) -> Value {
        self.mark(self.stage);
        let stages: serde_json::Map<String, Value> = NAMES
            .iter()
            .zip(self.micros)
            .filter(|(_, us)| *us > 0)
            .map(|(name, us)| (name.to_string(), json!(us as f64 / 1000.0)))
            .collect();
        json!({"format_version":"memory.write-timing/v1",
            "total_ms":self.started.elapsed().as_micros() as f64 / 1000.0,
            "stages_ms":stages,"last_stage":NAMES[self.stage as usize],"replayed":self.replayed})
    }
}
tokio::task_local! { static TIMELINE: RefCell<Timeline>; }

/// Times one write. Marks outside a capture are no-ops.
pub(in crate::memory) async fn capture<T>(future: impl Future<Output = T>) -> (T, Value) {
    let now = Instant::now();
    let timeline = Timeline {
        started: now,
        previous: now,
        stage: Stage::Admission,
        micros: [0; NAMES.len()],
        replayed: false,
    };
    TIMELINE
        .scope(RefCell::new(timeline), async move {
            let result = future.await;
            let report = TIMELINE.with(|t| t.borrow_mut().report());
            (result, report)
        })
        .await
}

pub(in crate::memory) fn mark(stage: Stage) {
    let _ = TIMELINE.try_with(|t| t.borrow_mut().mark(stage));
}

/// The reply came from an earlier request's committed receipt.
pub(in crate::memory) fn replayed() {
    let _ = TIMELINE.try_with(|t| t.borrow_mut().replayed = true);
}

/// A timing mark in production. Disposable tests can suspend one exact stage
/// (for example a slow promotion) without sleeps.
pub(in crate::memory) async fn checkpoint(stage: Stage) {
    mark(stage);
    #[cfg(test)]
    if let Ok(hook) = TEST_STAGE.try_with(Clone::clone) {
        hook(stage).await;
    }
}
#[cfg(test)]
pub(in crate::memory) type StageHook = std::sync::Arc<
    dyn Fn(Stage) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync,
>;
#[cfg(test)]
tokio::task_local! { pub(in crate::memory) static TEST_STAGE: StageHook; }

/// One content-free stderr line (the service journal), `memory_request_timing`
/// followed by JSON with fixed names, codes and durations only.
pub(in crate::memory) fn log(line: Value) {
    eprintln!("memory_request_timing {line}");
}

/// Client routes log only slow requests unless every request is asked for
/// (`TRICKTIC_MEMORY_REQUEST_TIMING=all`). Host writes always log.
pub(in crate::memory) fn log_request(total_ms: f64) -> bool {
    static ALL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    total_ms >= 1000.0
        || *ALL
            .get_or_init(|| std::env::var("TRICKTIC_MEMORY_REQUEST_TIMING").as_deref() == Ok("all"))
}

/// `Server-Timing` header value: `<stage>;dur=<ms>` entries and the total.
pub(in crate::memory) fn server_timing(report: &Value) -> String {
    // Stage order, not map order.
    let mut parts: Vec<String> = NAMES
        .iter()
        .filter_map(|k| {
            report["stages_ms"][*k]
                .as_f64()
                .map(|ms| format!("{k};dur={ms:.1}"))
        })
        .collect();
    if let Some(total) = report["total_ms"].as_f64() {
        parts.push(format!("total;dur={total:.1}"));
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn stages_partition_the_write_without_content() {
        let ((), report) = capture(async {
            tokio::time::advance(std::time::Duration::from_millis(5)).await;
            mark(Stage::Dedupe);
            tokio::time::advance(std::time::Duration::from_millis(40)).await;
            mark(Stage::Promotion);
            tokio::time::advance(std::time::Duration::from_millis(7)).await;
            replayed();
        })
        .await;
        assert_eq!(report["format_version"], "memory.write-timing/v1");
        assert_eq!(report["stages_ms"]["admission"], 5.0);
        assert_eq!(report["stages_ms"]["dedupe"], 40.0);
        assert_eq!(report["stages_ms"]["promotion"], 7.0);
        assert_eq!(report["total_ms"], 52.0);
        assert_eq!(report["last_stage"], "promotion");
        assert_eq!(report["replayed"], true);
        assert_eq!(
            server_timing(&report),
            "admission;dur=5.0, dedupe;dur=40.0, promotion;dur=7.0, total;dur=52.0"
        );
        // Marks outside a capture are ignored.
        mark(Stage::Commit);
    }
}
