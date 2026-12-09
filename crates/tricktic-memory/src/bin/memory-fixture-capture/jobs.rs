use super::*;
use memory_protocol::memory::jobs::{Purpose, Reference, SourceRef, Submission};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tricktic_memory::memory::{
    jobs::{self, processing::consolidation::Consolidation},
    ports::{Model, Permit},
};
struct NoModel(AtomicUsize);
#[async_trait::async_trait]
impl Model for NoModel {
    fn cloud(&self) -> bool {
        false
    }
    async fn call(
        &self,
        _: &Permit<'_>,
        _: &str,
        _: &Value,
    ) -> std::result::Result<Value, jobs::registry::Failure> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(jobs::registry::Failure::Unavailable)
    }
}
pub(super) async fn enqueue(
    pool: &PgPool,
    scope: &Scope,
    fence: &Fence,
    r: &Receipt,
) -> Result<Uuid> {
    let model = Arc::new(NoModel(AtomicUsize::new(0)));
    let mut registry = jobs::registry::Registry::default();
    jobs::processing::register(&mut registry);
    Consolidation::new(
        pool.clone(),
        AuthoritySelection::OwnedFixture,
        model.clone(),
        model.clone(),
    )
    .register(&mut registry)?;
    let worker = jobs::Worker::new(pool.clone(), AuthoritySelection::OwnedFixture, registry);
    let request = Submission {
        version: 1,
        kind: "memory.consolidate".into(),
        idempotency_key: Uuid::new_v4(),
        payload: json!({"direct_handoff":true}),
        reference: Reference {
            scope: scope.clone(),
            fence: fence.clone(),
            egress_revision: 1,
            workspace_id: Some(r.workspace),
            observation_id: Some(r.observation),
            purpose: Purpose::Learning,
            sources: vec![SourceRef {
                family: "capture".into(),
                id: r.handoff.to_string(),
                revision: 1,
                lineage: r.lineage,
                incarnation: r.incarnation,
            }],
        },
    };
    let receipt = worker.submit(request.clone()).await?;
    let retry = worker.submit(request).await?;
    if receipt != retry
        || receipt.state != "queued"
        || receipt.attempts != 0
        || receipt.checkpoint != 0
        || receipt.dispatched
        || model.0.load(Ordering::SeqCst) != 0
    {
        bail!("fixture job admission differs");
    }
    // Never run a worker or label this admitted job as completed processing.
    Ok(receipt.id)
}
