//! Fixed-cardinality subspans. They overlap stage totals and are not additive.
use super::*;

#[derive(Clone, Copy)]
pub(in crate::memory) enum Detail {
    Pool,
    BindingAdmission,
    ProviderSerialization,
    ProviderCapacity,
    Cancellation,
    EngineAdmission,
}
const DETAILS: [&str; 6] = [
    "pool",
    "binding_admission",
    "provider_serialization",
    "provider_capacity",
    "cancellation",
    "engine_admission",
];
#[derive(Clone, Copy)]
pub(in crate::memory) enum Change {
    Corpus,
    Model,
    Authority,
    Policy,
    Permission,
    Erasure,
    Grant,
    Expiry,
}
const CHANGES: [&str; 8] = [
    "corpus",
    "model",
    "authority",
    "policy",
    "permission",
    "erasure",
    "grant",
    "expiry",
];
pub(super) struct Details {
    micros: [u64; DETAILS.len()],
    cancelled: [u8; DETAILS.len()],
    changes: [u8; CHANGES.len()],
    cache: [[u8; 2]; 2],
    pub snapshot: Instant,
    age_ms: u64,
    remaining_ms: u64,
}
impl Details {
    #[cfg(test)]
    pub(super) fn fill_for_test(&mut self) {
        self.micros.fill(u32::MAX as u64);
        self.cancelled.fill(u8::MAX);
        self.changes.fill(u8::MAX);
        self.cache.fill([u8::MAX; 2]);
        self.age_ms = 3400;
        self.remaining_ms = 3400;
    }
    pub fn new(now: Instant) -> Self {
        Self {
            micros: [0; DETAILS.len()],
            cancelled: [0; DETAILS.len()],
            changes: [0; CHANGES.len()],
            cache: [[0; 2]; 2],
            snapshot: now,
            age_ms: 0,
            remaining_ms: 0,
        }
    }
    pub fn report(&self) -> Value {
        let spans: serde_json::Map<String, Value> = DETAILS
            .iter()
            .enumerate()
            .filter(|(i, _)| self.micros[*i] > 0 || self.cancelled[*i] > 0)
            .map(|(i, name)| {
                (
                    name.to_string(),
                    json!([self.micros[i] / 1000, self.cancelled[i]]),
                )
            })
            .collect();
        let changes: serde_json::Map<String, Value> = CHANGES
            .iter()
            .enumerate()
            .filter(|(i, _)| self.changes[*i] > 0)
            .map(|(i, name)| (name.to_string(), json!(self.changes[i])))
            .collect();
        json!({"spans_ms_cancelled":spans,"changes":changes,
            "cache_hit_miss":{"selection":self.cache[0],"embedding":self.cache[1]},
            "snapshot_age_ms":self.age_ms,"remaining_ms":self.remaining_ms})
    }
}
struct Span {
    detail: Detail,
    start: Instant,
    complete: bool,
}
impl Drop for Span {
    fn drop(&mut self) {
        let _ = TIMELINE.try_with(|t| {
            let mut t = t.borrow_mut();
            let i = self.detail as usize;
            t.details.micros[i] =
                t.details.micros[i].saturating_add(self.start.elapsed().as_micros() as u64);
            if !self.complete {
                t.details.cancelled[i] = t.details.cancelled[i].saturating_add(1);
            }
        });
    }
}
pub(in crate::memory) async fn measure<T>(detail: Detail, future: impl Future<Output = T>) -> T {
    if !active() {
        return future.await;
    }
    let mut span = Span {
        detail,
        start: Instant::now(),
        complete: false,
    };
    let value = future.await;
    span.complete = true;
    value
}
pub(in crate::memory) fn transition(change: Change, snapshot: Instant) {
    if !active() {
        return;
    }
    let _ = TIMELINE.try_with(|t| {
        let mut t = t.borrow_mut();
        let i = change as usize;
        t.details.changes[i] = t.details.changes[i].saturating_add(1);
        t.details.age_ms = snapshot.elapsed().as_millis() as u64;
        t.details.remaining_ms =
            (t.budget_ms - 100).saturating_sub(t.started.elapsed().as_millis() as u64);
    });
}
pub(in crate::memory) fn snapshot_started() -> Instant {
    TIMELINE
        .try_with(|t| t.borrow().details.snapshot)
        .unwrap_or_else(|_| Instant::now())
}
pub(in crate::memory) fn cache(embedding: bool, hit: bool) {
    if !active() {
        return;
    }
    let _ = TIMELINE.try_with(|t| {
        let mut t = t.borrow_mut();
        let n = &mut t.details.cache[usize::from(embedding)][usize::from(!hit)];
        *n = n.saturating_add(1);
    });
}
