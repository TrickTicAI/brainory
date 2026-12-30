//! Real HTTP/worker pipeline on freshly imported fake model configuration.
use super::*;
use crate::memory::{
    jobs,
    providers::{embeddings, generation},
    service::{settings, Authority},
};
use memory_protocol::memory::providers::roles::Role;
use tower::ServiceExt;

struct Models;
#[async_trait::async_trait]
impl adapters::Adapter for Models {
    fn catalog(&self) -> Vec<adapters::CatalogEntry> {
        vec![]
    }
    fn offers(&self, _: &Model) -> bool {
        true
    }
    fn synthetic_probe(&self, _: &Model) -> Value {
        panic!("imported models must work without a setup probe")
    }
    fn sends(&self, _: &Model, _: &Value) -> bool {
        true
    }
    fn credential(&self, _: &Model) -> Option<&'static str> {
        Some("fixture")
    }
    fn generation_modes(
        &self,
        _: &Model,
    ) -> Vec<memory_protocol::memory::providers::generation::Mode> {
        memory_protocol::memory::providers::generation::Mode::ALL.to_vec()
    }
    fn generation_retention(
        &self,
        _: &Model,
    ) -> Option<memory_protocol::memory::providers::generation::Retention> {
        Some(memory_protocol::memory::providers::generation::Retention::CollectionDenied)
    }
    async fn call(
        &self,
        _: &crate::memory::ports::Permit<'_>,
        model: &Model,
        material: Option<&crate::memory::providers::credentials::Material>,
        input: &Value,
    ) -> std::result::Result<adapters::Reply, adapters::Failure> {
        assert!(material.is_some());
        let value = match model.capability {
            Capability::Embedding => {
                let mut v = vec![0.0; input["dimensions"].as_u64().unwrap() as usize];
                v[0] = 1.0;
                json!({"space":model.space,"vectors":input["texts"].as_array().unwrap().iter().map(|_|v.clone()).collect::<Vec<_>>()})
            }
            Capability::Rerank => {
                json!({"scores":input["documents"].as_array().unwrap().iter().map(|d|json!({"id":d["id"],"score":0.99})).collect::<Vec<_>>()})
            }
            Capability::StructuredGeneration => {
                use memory_protocol::memory::providers::generation::Mode as G;
                let r = generation::request(input).unwrap();
                let output = if matches!(r.mode, G::Distill | G::Reflection) {
                    json!({"facts":[{"title":"Invented CRM customer appointment preference","content":"The invented customer prefers afternoon appointments for future visits.","summary":"Afternoon appointments preferred.","tags":[],"kind":"semantic"},{"title":"Invented CRM customer reminder preference","content":"The invented customer prefers appointment reminders by email for future visits.","summary":"Email appointment reminders preferred.","tags":[],"kind":"semantic"}]})
                } else if matches!(r.mode, G::Quality | G::ReflectionQuality | G::Correction) {
                    json!({"results":r.evidence["candidates"].as_array().unwrap().iter().map(|c|json!({"id":c["id"],"score":0.99,"reason":"Explicit durable preference in the invented source."})).collect::<Vec<_>>()})
                } else {
                    generation::fake_output(input)
                };
                json!({"output":output})
            }
        };
        Ok(adapters::Reply {
            value,
            observed_model: model.model.clone(),
            billed_tokens: None,
            observed_revision: model.model_revision.clone(),
            cost: Cost::Observed { microusd: 1 },
        })
    }
}

async fn request(authority: &Authority, token: &str, path: &str, body: Value) -> Value {
    let response = authority
        .clone()
        .router()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri(path)
                .header("Authorization", format!("Bearer {token}"))
                .header("Content-Type", "application/json")
                .header("X-Memory-Scope", "project:crm-invented")
                .body(axum::body::Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap()
}

#[test]
fn throwaway_imported_models_capture_judge_and_recall_on_first_project_use() {
    // The in-process HTTP + worker + reranking future exceeds libtest's 2 MiB
    // debug stack. Bound the larger stack to this integration fixture only.
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(pipeline())
        })
        .unwrap()
        .join()
        .unwrap();
}

async fn pipeline() {
    let source = Fixture::new().await;
    let id = Uuid::new_v4();
    let sealed = source
        .service
        .custody
        .seal_account(
            source.scope.tenant_id,
            "fixture",
            id,
            1,
            b"invented-pipeline-key",
        )
        .unwrap();
    sqlx::query("INSERT INTO memory_provider_account_credentials(id,tenant_id,provider,sealed) VALUES($1,$2,'fixture',$3)").bind(id).bind(source.scope.tenant_id).bind(sealed).execute(&source.pool).await.unwrap();
    for surface in Role::ALL
        .into_iter()
        .flat_map(|r| r.surfaces().iter().copied())
    {
        let Assignment::Model { mut selection } = source.assignment() else {
            unreachable!()
        };
        selection.capability = capability(surface);
        if surface == Surface::Embedding {
            selection.provider = embeddings::OPENROUTER_VOYAGE.into();
            selection.model = embeddings::OPENROUTER_VOYAGE_MODEL.into();
            selection.model_revision = embeddings::revision(embeddings::OPENROUTER_VOYAGE)
                .unwrap()
                .into();
            selection.catalog_revision = embeddings::CATALOG.into();
            selection.parameters = BTreeMap::from([("dimensions".into(), json!(1024))]);
            selection.space = Some(embeddings::space::identity(&selection).unwrap());
        } else if Role::of(surface) == Some(Role::Judge) {
            selection.model = "fixture-judge".into();
        }
        let value = serde_json::to_value(Assignment::Model { selection }).unwrap();
        sqlx::query("INSERT INTO memory_provider_assignments(binding_id,surface,active,active_health) VALUES($1,$2,$3,'ready')").bind(source.scope.binding_id).bind(surface.key()).bind(&value).execute(&source.pool).await.unwrap();
        sqlx::query("INSERT INTO memory_account_model_defaults(account_id,surface,assignment,revision) VALUES($1,$2,$3,1)").bind(source.scope.tenant_id).bind(surface.key()).bind(value).execute(&source.pool).await.unwrap();
    }
    let snapshot = super::super::throwaway::read(
        &source.pool,
        source.scope.tenant_id,
        source.scope.binding_id,
        false,
    )
    .await
    .unwrap();
    let (pool, _scratch) = database::isolated_pool().await;
    let owner = settings::first_run(&pool, "http://127.0.0.1:1")
        .await
        .unwrap();
    let global: Uuid =
        sqlx::query_scalar("SELECT id FROM memory_facade_bindings WHERE account_id=$1")
            .bind(owner.account_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    let context = crate::memory::runtime_authority::RuntimeAuthority::serving(pool.clone());
    let adapters: BTreeMap<String, Arc<dyn adapters::Adapter>> =
        ["fixture", embeddings::OPENROUTER_VOYAGE]
            .into_iter()
            .map(|p| (p.into(), Arc::new(Models) as Arc<dyn adapters::Adapter>))
            .collect();
    let providers =
        Providers::with_context(context.clone(), Arc::new(Custody::fixture()), adapters);
    assert!(providers
        .import_throwaway(
            snapshot,
            &source.service.custody,
            owner.account_id,
            global,
            50
        )
        .await
        .unwrap()
        .is_empty());
    let (registry, providers) =
        jobs::startup::learning_registry_with_context(context.clone(), providers).unwrap();
    let worker = jobs::Worker::with_context(context.clone(), registry).unwrap();
    let authority = Authority::with_context(context)
        .with_providers(providers)
        .unwrap();
    let token = "memhost_invented_throwaway_pipeline";
    sqlx::query("INSERT INTO memory_host_credentials(id,account_id,token_hash,expires_at) VALUES($1,$2,$3,now()+interval '1 hour')").bind(Uuid::new_v4()).bind(owner.account_id).bind(crate::auth::hash_secret(token)).execute(&pool).await.unwrap();
    let handoff=request(&authority,token,"/api/memory/v1/host/handoff",json!({"agent":"codex","session_id":"invented-crm-note","key":"invented-crm-note","phase":"final","summary":"The invented CRM customer prefers afternoon appointments and email reminders for all future visits.","files_touched":[],"commands_run":[],"usage":{},"effort":{}})).await;
    assert!(handoff["id"].is_string());
    for _ in 0..30 {
        worker.dispatch_learning().await.unwrap();
        if !worker.run_one().await.unwrap() {
            break;
        }
    }
    let kept:Vec<String>=sqlx::query_scalar("SELECT result_id FROM memory_write_candidates WHERE status='promoted' AND result_id IS NOT NULL").fetch_all(&pool).await.unwrap();
    assert!(
        kept.len() >= 2,
        "two kept memories are required to exercise Ranking"
    );
    let reply=request(&authority,token,"/api/memory/v1/mcp",json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"recall","arguments":{"query":"customer afternoon appointments","budget":{"max_items":10,"max_tokens":2000}}}})).await;
    let items = reply["result"]["structuredContent"]["recall"]["items"]
        .as_array()
        .expect("recall items");
    assert!(items.iter().any(|v| v["id"]
        .as_str()
        .is_some_and(|id| kept.iter().any(|k| k == id))));
    let surfaces: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT surface FROM memory_provider_usage WHERE state='succeeded'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    for surface in [
        "memory.distill",
        "memory.distill_quality_judge",
        "memory.embedding",
        "memory.rerank",
    ] {
        assert!(
            surfaces.iter().any(|s| s == surface),
            "missing model call: {surface}"
        );
    }
}
