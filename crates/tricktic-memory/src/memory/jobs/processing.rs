//! EX-CORE-13..23 add leaf modules and register them here, in dependency order.
//! Names are reservations, not successful no-op handlers.
use super::registry::Registry;
#[path = "consolidation/mod.rs"]
pub mod consolidation;
#[path = "entities/mod.rs"]
pub mod entities;
#[path = "reference_refresh/mod.rs"]
pub mod reference_refresh;
#[path = "reflection/mod.rs"]
pub mod reflection;
pub const KINDS: &[&str] = &[
    "memory.capture",
    "memory.client_setup",
    "memory.document_ingest",
    "memory.local_sync",
    "memory.consolidate",
    "memory.reflect",
    "memory.entities",
    "memory.reference_refresh",
    "memory.handoff",
    "memory.pointer_validate",
    "memory.procedure_outcome",
    "memory.usefulness_judge",
    "memory.candidate_judge",
    "memory.agent_write_judge",
    "memory.maintenance",
    "memory.retrieval_eval",
    "memory.auto_promotion_audit",
    "memory.effectiveness_eval",
    "memory.task_ready_evidence",
    "memory.task_ready_eval",
    "reports.memory_effectiveness",
    "memory.recall_replay",
    "memory.setup_verify",
    "memory.family_export",
    "memory.family_erase",
];
pub fn register(registry: &mut Registry) {
    registry
        .source(
            "capture",
            std::sync::Arc::new(crate::memory::capture::worker::CaptureSources),
        )
        .expect("capture source registered once");
    registry
        .source(
            "documents",
            std::sync::Arc::new(crate::memory::documents::family::DocumentSources),
        )
        .expect("document source registered once");
    registry
        .source(
            "local_sync",
            std::sync::Arc::new(crate::memory::local_sync::family::LocalSources),
        )
        .expect("local source registered once");
}
