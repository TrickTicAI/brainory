//! Fail-closed runtime limits. Existing receipt rows are the durable budget;
//! invalidation/erasure removes their evidence but never replenishes slots.
use super::*;
use memory_protocol::Uuid;

#[derive(Clone, Copy, Default, PartialEq, serde::Deserialize)]
pub(crate) enum Budget {
    #[default]
    #[serde(rename = "legacy_v1")]
    Legacy,
    #[serde(rename = "eligible_v2")]
    Eligible,
    /// EX-185: a restored benchmark copy records every lookup of its run,
    /// global memory included, for at most twelve hours. Reservations work as
    /// in `eligible_v2`; only the slot cap and the traced scopes differ.
    #[serde(rename = "benchmark_v1")]
    Benchmark,
}
impl Budget {
    /// Slots per binding and window.
    pub(crate) fn cap(self) -> i64 {
        if self == Budget::Benchmark {
            BENCHMARK_SLOTS
        } else {
            12
        }
    }
    /// Reservation-counted budgets (markers on the receipt, asked lookups too).
    pub(crate) fn reserved(self) -> bool {
        self != Budget::Legacy
    }
    fn traces(self, scope_type: &str) -> bool {
        scope_type == "project" || (self == Budget::Benchmark && scope_type == "global_user")
    }
}
pub(crate) const BENCHMARK_SLOTS: i64 = 2000;
const BENCHMARK_WINDOW_SECONDS: i64 = 12 * 3600;

#[derive(Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Window {
    pub start: i64,
    pub end: i64,
    pub bindings: Vec<Uuid>,
    #[serde(default)]
    pub budget: Budget,
}
impl Window {
    fn valid(&self) -> bool {
        self.start > 0
            && self.end > self.start
            && self.end - self.start
                <= if self.budget == Budget::Benchmark {
                    BENCHMARK_WINDOW_SECONDS
                } else {
                    7 * 86400
                }
            && !self.bindings.is_empty()
            && self.bindings.len()
                <= if self.budget == Budget::Benchmark {
                    5
                } else {
                    4
                }
            && self
                .bindings
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len()
                == self.bindings.len()
    }
    fn active(&self, now: i64) -> bool {
        self.valid() && self.start <= now && now < self.end
    }
}
#[cfg(test)]
tokio::task_local! { pub(crate) static TEST_WINDOW: Option<Window>; }
fn window() -> Option<Window> {
    #[cfg(test)]
    if let Ok(value) = TEST_WINDOW.try_with(Clone::clone) {
        return value;
    }
    static WINDOW: std::sync::OnceLock<Option<Window>> = std::sync::OnceLock::new();
    WINDOW
        .get_or_init(|| {
            if std::env::var("TRICKTIC_RECALL_CAUSAL_EVIDENCE").as_deref() != Ok("1") {
                return None;
            }
            let raw = std::env::var("TRICKTIC_RECALL_CAUSAL_WINDOW").ok()?;
            if raw.len() > 1024 {
                return None;
            }
            let value: Window = serde_json::from_str(&raw).ok()?;
            value.valid().then_some(value)
        })
        .clone()
}
pub(in crate::memory::retrieval) fn enabled() -> bool {
    match window() {
        Some(w) => w.active(OffsetDateTime::now_utc().unix_timestamp()),
        None => cfg!(test) && fixture_default(),
    }
}
fn fixture_default() -> bool {
    #[cfg(test)]
    {
        TEST_WINDOW.try_with(|_| ()).is_err()
    }
    #[cfg(not(test))]
    {
        false
    }
}
// Conservative budget: EVERY non-skipped hook receipt consumes a slot, even
// if it was a probe, denied learning, duplicated, or later erased. Thus there
// can be fewer than twelve useful samples, but never a refill after erasure.
async fn used(a: &mut Access, w: &Window, exclude: Option<Uuid>) -> Result<i64> {
    if w.budget.reserved() {
        return Ok(sqlx::query_scalar("SELECT count(*) FROM memory_retrieval_receipts WHERE binding_id=$1 AND diagnostic_window=$2 AND diagnostic_admission='reserved'")
            .bind(a.scope.binding_id).bind(w.start).fetch_one(&mut *a.tx).await?);
    }
    Ok(sqlx::query_scalar("SELECT count(*) FROM (SELECT 1 FROM memory_retrieval_receipts WHERE binding_id=$1 AND hook AND automatic_skip_reason IS NULL AND created_at>=to_timestamp($2) AND ($3::uuid IS NULL OR id<>$3) LIMIT 12) r")
        .bind(a.scope.binding_id).bind(w.start as f64).bind(exclude).fetch_one(&mut *a.tx).await?)
}
pub(in crate::memory::retrieval) async fn eligible(a: &mut Access, q: &Recall) -> Result<bool> {
    if !enabled()
        || !window()
            .map_or(Budget::Legacy, |w| w.budget)
            .traces(&a.scope.scope_type)
        || a.scope.read_only
        || a.effective_mode() != memory_protocol::memory::Mode::Learn
        || a.fence.paused
        || automatic::skip_reason(q, true).is_some()
        || !crate::memory::feedback::learning_eligible(a, q, Purpose::Recall, true).await?
        || q.query_source
            .as_deref()
            .is_some_and(|s| matches!(s, "probe" | "internal" | "setup" | "replay" | "recall_test"))
    {
        return Ok(false);
    }
    let Some(w) = window() else {
        return Ok(fixture_default());
    };
    if !w.bindings.contains(&a.scope.binding_id) {
        return Ok(false);
    }
    Ok(used(a, &w, None).await? < w.budget.cap())
}
/// EX-175: an asked lookup records per-candidate evidence only under an
/// eligible-reservation window that names its binding, with the candidate
/// switch on. It shares that window's twelve reserved slots with task starts;
/// a legacy-budget window never admits it.
pub(in crate::memory::retrieval) async fn deliberate_eligible(
    a: &mut Access,
    q: &Recall,
) -> Result<bool> {
    let Some(w) = window() else {
        return Ok(false);
    };
    if !enabled()
        || !super::candidates_enabled()
        || !w.budget.reserved()
        || !w.bindings.contains(&a.scope.binding_id)
        || !w.budget.traces(&a.scope.scope_type)
        || a.scope.read_only
        || a.effective_mode() != memory_protocol::memory::Mode::Learn
        || a.fence.paused
        || q.query_source
            .as_deref()
            .is_some_and(|s| matches!(s, "probe" | "internal" | "setup" | "replay" | "recall_test"))
        || !crate::memory::feedback::learning_eligible(a, q, Purpose::Recall, false).await?
    {
        return Ok(false);
    }
    Ok(used(a, &w, None).await? < w.budget.cap())
}
pub(in crate::memory::retrieval) async fn retain(
    a: &mut Access,
    q: &Recall,
    hook: bool,
    purpose: Purpose,
    receipt: Uuid,
    snapshot: &mut Value,
) -> Result<()> {
    let gate = snapshot
        .get_mut("automatic_gate")
        .and_then(Value::as_object_mut)
        .and_then(|g| g.remove("causal_evidence"));
    let asked = snapshot
        .as_object_mut()
        .and_then(|s| s.remove("deliberate_evidence"));
    if !matches!(purpose, Purpose::Recall) {
        return Ok(());
    }
    let mut evidence = if hook { gate } else { asked };
    // An asked lookup without evidence leaves no marker: only the lookups
    // that actually recorded candidates take one of the window's slots.
    if !hook && evidence.is_none() {
        return Ok(());
    }
    let Some(w) = window() else {
        if hook && eligible(a, q).await? {
            if let Some(e) = evidence {
                snapshot["automatic_gate"]["causal_evidence"] = e;
            }
        }
        return Ok(());
    };
    // Read-only scopes/sources cannot create diagnostic metadata or reservations.
    if !w.bindings.contains(&a.scope.binding_id)
        || (!hook && !w.budget.reserved())
        || !w.budget.traces(&a.scope.scope_type)
        || a.scope.read_only
        || a.effective_mode() != memory_protocol::memory::Mode::Learn
        || a.fence.paused
    {
        return Ok(());
    }
    // Never extend collection beyond the configured window, including metadata.
    if !w.active(OffsetDateTime::now_utc().unix_timestamp()) {
        return Ok(());
    }
    let learning = crate::memory::feedback::learning_eligible(a, q, purpose, hook).await?;
    let mut count = 0;
    let reason = if !w.active(OffsetDateTime::now_utc().unix_timestamp()) {
        "expired"
    } else if !learning {
        "skipped"
    } else {
        // Nonwaiting reservation, held through receipt commit across processes.
        let locked: bool =
            sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended($1,115110))")
                .bind(a.scope.binding_id.to_string())
                .fetch_one(&mut *a.tx)
                .await?;
        if !locked {
            "contended"
        } else {
            count = used(a, &w, Some(receipt)).await?;
            let duplicate: bool = if let Some(event) =
                q.automatic_event_id.filter(|_| w.budget.reserved())
            {
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_retrieval_receipts WHERE binding_id=$1 AND diagnostic_window=$2 AND diagnostic_admission='reserved' AND automatic_event_id=$3)")
                    .bind(a.scope.binding_id).bind(w.start).bind(event).fetch_one(&mut *a.tx).await?
            } else {
                false
            };
            if count >= w.budget.cap() {
                "exhausted"
            } else if !w.active(OffsetDateTime::now_utc().unix_timestamp()) {
                "expired"
            } else if w.budget.reserved() && duplicate {
                "duplicate"
            } else if evidence.is_none() {
                "unavailable"
            } else {
                "reserved"
            }
        }
    };
    if w.budget.reserved() {
        // The marker contains no query/item/source content and is never refunded.
        sqlx::query("UPDATE memory_retrieval_receipts SET diagnostic_window=$2,diagnostic_admission=$3 WHERE id=$1")
            .bind(receipt).bind(w.start).bind(reason).execute(&mut *a.tx).await?;
    }
    if reason == "reserved" {
        let e = evidence.as_mut().unwrap();
        e["collection"] = json!({"start":w.start,"end":w.end,"cap":w.budget.cap(),"slot":count+1,
            "budget":match w.budget {
                Budget::Eligible => "eligible_reservations_including_erased/v2",
                Budget::Benchmark => "benchmark_copy_reservations/v1",
                Budget::Legacy => "all_non_skipped_hook_receipts_including_excluded_and_erased/v1"}});
        if hook {
            snapshot["automatic_gate"]["causal_evidence"] = evidence.unwrap();
        } else {
            snapshot["deliberate_evidence"] = evidence.unwrap();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mem115_window_bounds_are_fail_closed() {
        let mut w = Window {
            start: 100,
            end: 100 + 7 * 86400,
            bindings: vec![Uuid::new_v4()],
            budget: Budget::Legacy,
        };
        assert!(!w.active(99));
        assert!(w.active(100));
        assert!(!w.active(w.end));
        w.end += 1;
        assert!(!w.valid());
        w.end = 101;
        w.bindings.push(w.bindings[0]);
        assert!(!w.valid());
    }

    #[test]
    fn mem185_benchmark_window_is_short_and_traces_global_memory() {
        let mut w = Window {
            start: 100,
            end: 100 + 12 * 3600,
            bindings: (0..5).map(|_| Uuid::new_v4()).collect(),
            budget: Budget::Benchmark,
        };
        assert!(w.valid());
        w.end += 1;
        assert!(!w.valid(), "a benchmark window lasts at most twelve hours");
        w.end -= 1;
        w.bindings.push(Uuid::new_v4());
        assert!(!w.valid(), "four projects and global memory at most");
        assert!(Budget::Benchmark.traces("global_user"));
        assert!(!Budget::Eligible.traces("global_user"));
        assert!(Budget::Eligible.traces("project"));
        assert_eq!(Budget::Eligible.cap(), 12);
        assert_eq!(Budget::Benchmark.cap(), BENCHMARK_SLOTS);
        let parsed: Window = serde_json::from_str(
            r#"{"start":1,"end":2,"bindings":["00000000-0000-0000-0000-000000000001"],"budget":"benchmark_v1"}"#,
        )
        .unwrap();
        assert!(parsed.budget == Budget::Benchmark);
    }
}
