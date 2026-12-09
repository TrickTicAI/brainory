//! Explicit composition, separate from assignments and activation. A registered
//! handler is not proof of source coverage, configured models or live readiness.
use super::*;
use crate::memory::{
    feedback::Feedback, graph::Graph, providers::registry::Providers, quality::Quality,
};
use memory_protocol::memory::providers::Surface;

/// Build the same real registry for the standalone worker and the service's
/// submit/readiness ports. Models are resolved for each job. Durable
/// per-binding assignments, probe receipts, budgets and egress still apply.
pub fn learning_registry(
    pool: PgPool,
    selection: AuthoritySelection,
    providers: Providers,
) -> Result<(registry::Registry, Providers)> {
    learning_registry_with_context(RuntimeAuthority::selected(pool, selection), providers)
}

pub fn learning_registry_with_context(
    context: RuntimeAuthority,
    providers: Providers,
) -> Result<(registry::Registry, Providers)> {
    if !context.enabled() || !context.same_context(providers.context()) {
        return Err(Error::Unavailable);
    }
    let mut registry = registry::Registry::for_context(context.clone());
    processing::register(&mut registry);
    reindex::register(&mut registry);
    // Entities registers this same loader in the worker below. Model admission
    // needs it too, before dispatching extracted candidate content.
    let mut sources = registry.sources.clone();
    sources.insert(
        "candidates".into(),
        Arc::new(crate::memory::graph::CandidateSources),
    );
    // The agent write judge registers this loader with consolidation.
    sources.insert(
        processing::consolidation::judge::FAMILY.into(),
        Arc::new(processing::consolidation::judge::AgentWrites),
    );
    sources.insert(
        crate::memory::feedback::global::FAMILY.into(),
        Arc::new(crate::memory::feedback::global::GlobalSources { cloud: false }),
    );
    let providers = providers.with_generation_sources(sources);
    let port = |surface| {
        providers
            .worker_generation(surface)
            .map_err(|_| Error::Unavailable)
    };
    processing::consolidation::Consolidation::from_store(
        context.store(),
        port(Surface::Distill)?,
        port(Surface::DistillQualityJudge)?,
    )
    .register(&mut registry)?;
    processing::entities::Entities::new(
        Graph::from_store(context.store()),
        port(Surface::Distill)?,
    )
    .register(&mut registry)?;
    let store = context.store();
    Feedback::new(store.clone()).register_judge(&mut registry, port(Surface::UsefulnessJudge)?)?;
    Quality::new(store).register_auditor(&mut registry, port(Surface::PromotionAuditJudge)?)?;
    let providers = providers.with_generation_workers(&registry);
    Ok((registry, providers))
}
