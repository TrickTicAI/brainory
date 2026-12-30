//! Fixed, content-free, request-local stage timings. No identifiers or inputs.
//! Stages partition wall time; provider sub-stages replace their enclosing stage.
use serde_json::{json, Value};
use std::{cell::RefCell, future::Future};
use tokio::time::Instant;
mod details;
#[cfg(test)]
pub(in crate::memory) mod test_clock;
pub(in crate::memory) use details::{cache, measure, snapshot_started, transition, Change, Detail};

/// The present, against which a memory's validity is held. A test can move it.
pub(super) fn now() -> time::OffsetDateTime {
    #[cfg(test)]
    if let Ok(now) = test_clock::NOW.try_with(|now| *now.lock().unwrap()) {
        return now;
    }
    time::OffsetDateTime::now_utc()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::memory) enum Stage {
    Observation,
    Authorization,
    SelectionCache,
    Embedding,
    Readmission,
    CandidateSql,
    CandidateHydration,
    CandidateReadmission,
    Fusion,
    Rerank,
    RerankAuthorization,
    RerankHydration,
    RerankSelection,
    RerankDispatch,
    RerankReceipt,
    RerankReadmission,
    RerankVerification,
    PostRerankAuthorization,
    RelevanceSelection,
    AutomaticGate,
    CacheWrite,
    Delivery,
    EmbeddingAdmission,
    EmbeddingDispatch,
    EmbeddingReceipt,
    EmbeddingVerification,
    RerankProviderAdmission,
    DeliveryHydration,
    DeliveryGraph,
    DeliveryOmissions,
    DeliveryReceipt,
}
const NAMES: [&str; 31] = [
    "observation",
    "authorization",
    "selection_cache",
    "embedding",
    "readmission",
    "candidate_sql",
    "candidate_hydration",
    "candidate_readmission",
    "fusion",
    "rerank",
    "rerank_authorization",
    "rerank_hydration",
    "rerank_selection",
    "rerank_dispatch",
    "rerank_receipt",
    "rerank_readmission",
    "rerank_verification",
    "post_rerank_authorization",
    "relevance_selection",
    "automatic_gate",
    "cache_write",
    "delivery",
    "embedding_admission",
    "embedding_dispatch",
    "embedding_receipt",
    "embedding_verification",
    "rerank_provider_admission",
    "delivery_hydration",
    "delivery_graph",
    "delivery_omissions",
    "delivery_receipt",
];
struct Timeline {
    budget_ms: u64,
    started: Instant,
    previous: Instant,
    stage: Stage,
    micros: [u64; NAMES.len()],
    timeouts: [u8; NAMES.len()],
    attempts: u8,
    expired: [u8; NAMES.len()],
    details: details::Details,
    http_admission_ms: Option<u64>,
    detailed: bool,
}
impl Timeline {
    fn new(budget_ms: u64) -> Self {
        let now = Instant::now();
        Self {
            budget_ms,
            started: now,
            previous: now,
            stage: Stage::Observation,
            micros: [0; NAMES.len()],
            timeouts: [0; NAMES.len()],
            attempts: 0,
            expired: [0; NAMES.len()],
            details: details::Details::new(now),
            http_admission_ms: HTTP_ADMISSION.try_with(|t| t.borrow().1).ok().flatten(),
            detailed: diagnostics_enabled(),
        }
    }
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
        let timeouts: serde_json::Map<String, Value> = NAMES
            .iter()
            .zip(self.timeouts)
            .filter(|(_, count)| *count > 0)
            .map(|(name, count)| (name.to_string(), json!(count)))
            .collect();
        let expired: serde_json::Map<String, Value> = NAMES
            .iter()
            .zip(self.expired)
            .filter(|(_, n)| *n > 0)
            .map(|(name, n)| (name.to_string(), json!(n)))
            .collect();
        let mut report = json!({"format_version":"memory.recall-timing/v1",
            "total_ms":self.started.elapsed().as_micros() as f64 / 1000.0,
            "stages_ms":stages,"stage_timeouts":timeouts,
            "last_stage":NAMES[self.stage as usize],"attempts":self.attempts});
        if self.detailed {
            report["format_version"] = json!("memory.recall-timing/v2");
            report["expired_before_start"] = json!(expired);
            report["detail"] = self.details.report();
            report["http_admission_ms"] = json!(self.http_admission_ms);
        }
        report
    }
}
tokio::task_local! { static TIMELINE: RefCell<Timeline>; }
tokio::task_local! { static HTTP_ADMISSION: RefCell<(Instant, Option<u64>)>; }
fn diagnostics_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        cfg!(test) || std::env::var("TRICKTIC_RECALL_CAUSAL_TIMING").as_deref() == Ok("1")
    })
}
/// Begins at entry to the HTTP handler after body extraction. Socket/body wait
/// is not measured; direct engine calls explicitly report null.
pub(in crate::memory) async fn http_capture<T>(future: impl Future<Output = T>) -> T {
    if !diagnostics_enabled() {
        return future.await;
    }
    HTTP_ADMISSION
        .scope(RefCell::new((Instant::now(), None)), future)
        .await
}
pub(in crate::memory) fn http_admitted() {
    let _ = HTTP_ADMISSION.try_with(|t| {
        let mut t = t.borrow_mut();
        t.1 = Some(t.0.elapsed().as_millis() as u64);
    });
}

pub(in crate::memory) fn mark(stage: Stage) {
    let _ = TIMELINE.try_with(|t| t.borrow_mut().mark(stage));
}
pub(in crate::memory) fn active() -> bool {
    TIMELINE.try_with(|t| t.borrow().detailed).unwrap_or(false)
}
/// Production is a timing mark only. Disposable tests can suspend one exact
/// stage without sleeps, changing deadlines or suppressing downstream work.
pub(in crate::memory) async fn checkpoint(stage: Stage) {
    mark(stage);
    #[cfg(test)]
    if let Ok(hook) = TEST_STAGE.try_with(Clone::clone) {
        hook(stage).await;
    }
}
#[cfg(test)]
type StageHook = std::sync::Arc<
    dyn Fn(Stage) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync,
>;
#[cfg(test)]
tokio::task_local! { pub(in crate::memory) static TEST_STAGE: StageHook; }
pub(in crate::memory) fn timeout() {
    let _ = TIMELINE.try_with(|t| {
        let mut t = t.borrow_mut();
        let stage = t.stage as usize;
        t.timeouts[stage] = t.timeouts[stage].saturating_add(1);
    });
}
/// Bound database work using the same absolute stage deadline as dispatch.
/// Receipt settlement uses this deadline too. A cancelled settlement retains
/// its unfinalized usage row and unknown cost, never an invented success.
pub(in crate::memory) async fn bounded<T, E>(
    deadline: Instant,
    future: impl Future<Output = std::result::Result<T, E>>,
) -> crate::memory::providers::registry::Result<T>
where
    crate::memory::providers::registry::Error: From<E>,
{
    use crate::memory::providers::registry::Error;
    if Instant::now() >= deadline {
        let _ = TIMELINE.try_with(|t| {
            let mut t = t.borrow_mut();
            let stage = t.stage as usize;
            t.expired[stage] = t.expired[stage].saturating_add(1);
        });
        return Err(Error::Timeout);
    }
    match tokio::time::timeout_at(deadline, future).await {
        Ok(value) => value.map_err(Error::from),
        Err(_) => {
            timeout();
            Err(Error::Timeout)
        }
    }
}
/// Keep a small accounting reserve inside, never after, the original budget.
/// Slow settlement may remain unknown; useful retrieval still gets its delivery
/// reserve. This does not add a provider attempt or extend any stage deadline.
pub(in crate::memory) fn dispatch_deadline(deadline: Instant, limit_ms: u64) -> Instant {
    deadline - std::time::Duration::from_millis((limit_ms / 10).min(50))
}
pub(super) fn attempt() {
    let _ = TIMELINE.try_with(|t| {
        let mut t = t.borrow_mut();
        t.attempts = t.attempts.saturating_add(1);
        t.details.snapshot = Instant::now();
    });
}
pub(super) fn capture<T>(
    budget_ms: u64,
    future: impl Future<Output = T>,
) -> impl Future<Output = (T, Value)> {
    // Keep the large retrieval future out of caller/test stack frames. This is
    // one allocation per request, not one per timing mark.
    let future = Box::pin(future);
    TIMELINE.scope(RefCell::new(Timeline::new(budget_ms)), async move {
        let result = future.await;
        let report = TIMELINE.with(|t| t.borrow_mut().report());
        (result, report)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn stage_diagnostics_survive_timeout_and_do_not_cross_tasks() {
        let tasks = [Stage::CandidateSql, Stage::RerankHydration].map(|stage| {
            tokio::spawn(async move {
                capture(super::super::ASKED_MS, async {
                    attempt();
                    mark(stage);
                    tokio::time::timeout(Duration::from_millis(20), std::future::pending::<()>())
                        .await
                })
                .await
            })
        });
        for (task, stage) in tasks.into_iter().zip(["candidate_sql", "rerank_hydration"]) {
            let (result, report) = task.await.unwrap();
            assert!(result.is_err());
            assert_eq!(report["last_stage"], stage);
            assert_eq!(report["attempts"], 1);
            assert!(report["stages_ms"][stage].as_f64().unwrap() >= 20.0);
            let other = if stage == "candidate_sql" {
                "rerank_hydration"
            } else {
                "candidate_sql"
            };
            assert!(report["stages_ms"].get(other).is_none());
        }
        // Calls outside a traced recall cannot leak into the next request.
        mark(Stage::RerankDispatch);
        let (_, report) = capture(super::super::ASKED_MS, async {}).await;
        assert_eq!(report["attempts"], 0);
        assert_eq!(report["last_stage"], "observation");
    }

    #[tokio::test]
    async fn stage_diagnostics_report_bounds_and_stay_small() {
        let (result, report) = capture(super::super::ASKED_MS, async {
            mark(Stage::RerankSelection);
            bounded(Instant::now(), async {
                Ok::<_, crate::memory::providers::registry::Error>(())
            })
            .await
        })
        .await;
        assert_eq!(
            result,
            Err(crate::memory::providers::registry::Error::Timeout)
        );
        assert_eq!(report["expired_before_start"]["rerank_selection"], 1);
        assert!(report["stage_timeouts"].as_object().unwrap().is_empty());
        let mut full = Timeline::new(super::super::ASKED_MS);
        full.micros.fill(u32::MAX as u64);
        full.timeouts.fill(2);
        full.expired.fill(2);
        full.details.fill_for_test();
        let json = full.report().to_string();
        // PostgreSQL jsonb::text inserts a space after separators. Conservatively
        // count all separators, including any inside strings, for its 4 KiB cap.
        assert!(json.len() + json.matches(':').count() + json.matches(',').count() <= 4096);
        assert!(!json.contains("query"));
        full.detailed = false;
        let disabled = full.report();
        assert_eq!(disabled["format_version"], "memory.recall-timing/v1");
        for key in ["detail", "http_admission_ms", "expired_before_start"] {
            assert!(
                disabled.get(key).is_none(),
                "new telemetry must remain opt-in"
            );
        }
    }

    #[tokio::test]
    async fn mem111_expired_readmission_does_not_poll_or_report_lock_timeout() {
        let (result, report) = capture(super::super::ASKED_MS, async {
            mark(Stage::RerankReadmission);
            bounded(Instant::now(), async {
                panic!("expired readmission must not start database work");
                #[allow(unreachable_code)]
                Ok::<_, crate::memory::providers::registry::Error>(())
            })
            .await
        })
        .await;
        assert!(result.is_err());
        assert_eq!(report["expired_before_start"]["rerank_readmission"], 1);
        assert!(report["stage_timeouts"].as_object().unwrap().is_empty());
    }

    #[tokio::test]
    async fn mem111_cancelled_subspan_is_retained_without_changing_stage() {
        let (_, report) = capture(super::super::ASKED_MS, async {
            mark(Stage::RerankProviderAdmission);
            let mut future = Box::pin(measure(
                Detail::ProviderSerialization,
                std::future::pending::<()>(),
            ));
            // Poll once, then deliberately drop. No wall-clock synchronization.
            std::future::poll_fn(|cx| {
                assert!(future.as_mut().poll(cx).is_pending());
                std::task::Poll::Ready(())
            })
            .await;
            drop(future);
        })
        .await;
        assert_eq!(report["last_stage"], "rerank_provider_admission");
        assert_eq!(
            report["detail"]["spans_ms_cancelled"]["provider_serialization"][1],
            1
        );
    }
}
