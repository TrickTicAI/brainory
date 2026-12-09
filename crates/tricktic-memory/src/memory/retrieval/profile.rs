//! Opt-in, aggregate-only test instrumentation. Not compiled into the service.
use serde_json::json;
use std::time::Instant;

pub(super) struct Timeline {
    component: &'static str,
    previous: Option<Instant>,
    stages: Vec<(&'static str, f64)>,
    success: Option<bool>,
}
impl Timeline {
    pub(super) fn new(component: &'static str) -> Self {
        Self {
            component,
            previous: std::env::var_os("MEM92_PROFILE").map(|_| Instant::now()),
            stages: Vec::new(),
            success: None,
        }
    }
    pub(super) fn mark(&mut self, stage: &'static str) {
        if let Some(previous) = self.previous {
            self.stages
                .push((stage, previous.elapsed().as_secs_f64() * 1000.0));
            self.previous = Some(Instant::now());
        }
    }
    pub(super) fn end(&mut self, success: bool) {
        self.success = Some(success);
    }
}
impl Drop for Timeline {
    fn drop(&mut self) {
        if std::env::var_os("MEM92_PROFILE").is_some() {
            eprintln!(
                "MEM92_STAGE_AGGREGATE {}",
                json!({"component":self.component,"stages_ms":self.stages,
                "success":self.success,"limitations":"test instrumentation; null success denotes an early return, not a measured success; no real provider latency"})
            );
        }
    }
}
