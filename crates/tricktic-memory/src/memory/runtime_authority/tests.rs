use super::*;
use crate::memory::{
    jobs::{self, reindex::Reindex},
    providers::{credentials::Custody, registry::Providers, rerank::Rerank},
    quality::Quality,
    service::Authority,
};
use std::{collections::BTreeMap, sync::Arc};

fn pool() -> PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://fixture:fixture@127.0.0.1:1/unused_fixture")
        .unwrap()
}
fn providers(context: RuntimeAuthority) -> Providers {
    Providers::with_context(context, Arc::new(Custody::fixture()), BTreeMap::new())
}

#[tokio::test]
async fn context_requires_actual_pool_identity_and_exact_authority_selection() {
    let pool = pool();
    let root = RuntimeAuthority::owned_fixture(pool.clone());
    assert!(root.same_context(&root.clone()));
    assert!(root.same_context(&RuntimeAuthority::owned_fixture(pool.clone())));
    assert!(!root.same_context(&RuntimeAuthority::unavailable(pool)));
    // Identical URLs are insufficient; this is another SQLx allocation.
    assert!(!root.same_context(&RuntimeAuthority::owned_fixture(self::pool())));
}

#[tokio::test]
async fn model_components_reject_foreign_pool_or_disabled_context_before_dispatch() {
    let root = RuntimeAuthority::owned_fixture(pool());
    let providers = providers(root.clone());
    assert!(Reindex::with_context(root.clone(), providers.clone()).is_ok());
    assert!(Rerank::with_context(root.clone(), providers.clone()).is_ok());
    let legacy = Rerank::new(pool(), AuthoritySelection::OwnedFixture, providers.clone());
    // Scoped retrieval can reach the provider through the reranker: disabling
    // only the rerank store would leave query embeddings enabled on another root.
    assert!(!legacy.providers.context().enabled());
    for other in [
        RuntimeAuthority::owned_fixture(pool()),
        RuntimeAuthority::unavailable(root.pool().clone()),
    ] {
        assert!(matches!(
            Reindex::with_context(other.clone(), providers.clone()),
            Err(jobs::reindex::Error::Unavailable)
        ));
        assert!(matches!(
            Rerank::with_context(other, providers.clone()),
            Err(crate::memory::providers::registry::Error::Unavailable)
        ));
    }
}

#[tokio::test]
async fn worker_requires_registry_from_the_same_runtime_root() {
    let root = RuntimeAuthority::owned_fixture(pool());
    let registry = || jobs::registry::Registry::for_context(root.clone());
    assert!(jobs::Worker::with_context(root.clone(), registry()).is_ok());
    assert!(matches!(
        jobs::Worker::with_context(root.clone(), jobs::registry::Registry::default()),
        Err(jobs::Error::Unavailable)
    ));
    let other = pool();
    assert!(matches!(
        jobs::Worker::with_context(RuntimeAuthority::owned_fixture(other.clone()), registry()),
        Err(jobs::Error::Unavailable)
    ));
    // The legacy fixture constructor also cannot rebind a configured registry.
    let worker = jobs::Worker::new(other, AuthoritySelection::OwnedFixture, registry());
    assert_eq!(
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            jobs::startup::run(worker)
        )
        .await
        .expect("disabled worker must reject before spawning loops"),
        Err(jobs::Error::Unavailable)
    );
}

#[tokio::test]
async fn unavailable_root_never_loads_profiles_leases_quality_or_authenticates() {
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;
    let root = RuntimeAuthority::unavailable(pool());
    assert!(matches!(
        jobs::startup::configured_registry_with_context(
            root.clone(),
            std::path::Path::new("/unused-profile")
        ),
        Err(jobs::Error::Unavailable)
    ));
    assert_eq!(
        Quality::run_due(&root).await,
        Err(crate::memory::store::items::Error::Unavailable)
    );
    let response = Authority::with_context(root)
        .router()
        .oneshot(
            Request::builder()
                .uri("/api/memory/v1/binding")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
}

// These ports are deliberately never called: composition must reject a foreign
// or disabled authority before registering runnable handlers.
struct UncalledModel;
#[async_trait::async_trait]
impl crate::memory::ports::Model for UncalledModel {
    fn cloud(&self) -> bool {
        false
    }
    async fn call(
        &self,
        _: &crate::memory::ports::Permit<'_>,
        _: &str,
        _: &serde_json::Value,
    ) -> std::result::Result<serde_json::Value, jobs::registry::Failure> {
        panic!("composition validation must not call a model")
    }
}
#[tokio::test]
async fn nested_stores_retain_the_supplied_composition_and_disabled_graph_cannot_enable_it() {
    let root = RuntimeAuthority::owned_fixture(pool());
    let store = root.store();
    let graph = crate::memory::graph::Graph::from_store(store.clone());
    assert!(Arc::ptr_eq(&root.composition, &store.context().composition));
    assert!(Arc::ptr_eq(
        &root.composition,
        &graph.store.context().composition
    ));
    let disabled = RuntimeAuthority::unavailable(root.pool().clone());
    let disabled_graph = crate::memory::graph::Graph::from_store(disabled.store());
    let scope:memory_protocol::memory::Scope=serde_json::from_value(serde_json::json!({
        "tenant_id":memory_protocol::Uuid::new_v4(),"actor_id":memory_protocol::Uuid::new_v4(),
        "installation_id":memory_protocol::Uuid::new_v4(),"authority_id":memory_protocol::Uuid::new_v4(),
        "authority_epoch":1,"binding_id":memory_protocol::Uuid::new_v4(),"binding_revision":1,
        "repository_id":null,"scope_type":"global_user","upstream_owner_id":"synthetic", "upstream_project_id":"synthetic",
        "actor_kind":"agent","grant_revision":1,"capabilities":["recall"],"sensitivities":["internal"],"read_only":true
    })).unwrap();
    assert!(matches!(
        disabled_graph.store.retrieval_replay_lease(&scope).await,
        Err(crate::memory::store::items::Error::Unavailable)
    ));
}
#[tokio::test]
async fn consolidation_cannot_register_into_a_foreign_or_disabled_runtime() {
    use jobs::processing::consolidation::Consolidation;
    let root = RuntimeAuthority::owned_fixture(pool());
    let service = Consolidation::from_store(
        root.store(),
        Arc::new(UncalledModel),
        Arc::new(UncalledModel),
    );
    let mut good = jobs::registry::Registry::for_context(root.clone());
    service.register(&mut good).unwrap();
    assert!(good.available().contains(&"memory.consolidate"));
    for wrong in [
        RuntimeAuthority::owned_fixture(pool()),
        RuntimeAuthority::unavailable(root.pool().clone()),
    ] {
        let mut registry = jobs::registry::Registry::for_context(wrong);
        assert_eq!(
            service.register(&mut registry),
            Err(jobs::Error::Unavailable)
        );
        assert!(registry.available().is_empty());
    }
    let disabled = Consolidation::from_store(
        RuntimeAuthority::unavailable(root.pool().clone()).store(),
        Arc::new(UncalledModel),
        Arc::new(UncalledModel),
    );
    assert_eq!(
        disabled.register(&mut jobs::registry::Registry::for_context(root)),
        Err(jobs::Error::Unavailable)
    );
}
