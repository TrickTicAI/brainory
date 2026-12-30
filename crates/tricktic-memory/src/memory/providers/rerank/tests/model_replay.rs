//! Offline model-study inputs use the production renderers, never guessed text.
use super::*;
use sha2::{Digest, Sha256};

fn rendered_case(case: &Value) -> Value {
    let query = case["query"].as_str().unwrap();
    let documents: Vec<_> = case["documents"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["current"] == true && d["scope"] != "other_project")
        .map(|doc| {
            // Same synthetic record representation as the EX-90 selector
            // fixture. Labels and outcome are never part of provider inputs.
            let mut record = domain::tests::record();
            record.id = doc["id"].as_str().unwrap().into();
            record.aliases.clear();
            record.title = doc["text"].as_str().unwrap().into();
            record.summary.clear();
            record.content = record.title.clone();
            json!({"id":record.id,
                "embedding_text":crate::memory::jobs::reindex::evaluation_document_text(&record),
                "rerank_text":source::text_for_query(query, &record)})
        })
        .collect();
    json!({"case_id":case["id"],"split":case["split"],"query":query,
        "evidence_digest":case["evidence_digest"],"documents":documents})
}

#[test]
fn runtime_model_inputs_use_production_renderers() {
    let case = json!({"id":"render-smoke","split":"development","query":"EXR-71 deploy",
        "evidence_digest":"synthetic-smoke",
        "documents":[{"id":"fact","text":"EXR-71 deploy command","scope":"project","current":true},
                     {"id":"foreign","text":"Private other project","scope":"other_project","current":true},
                     {"id":"expired","text":"Old instruction","scope":"project","current":false}]});
    let rendered = rendered_case(&case);
    assert_eq!(rendered["documents"].as_array().unwrap().len(), 1);
    assert_eq!(
        rendered["documents"][0]["embedding_text"],
        "EXR-71 deploy command\n\nEXR-71 deploy command"
    );
    assert_eq!(
        rendered["documents"][0]["rerank_text"],
        "Identifier match: exact\nEXR-71 deploy command\n\nEXR-71 deploy command"
    );
    assert!(rendered.get("relevant").is_none());
    assert!(rendered.get("harmful").is_none());
    let Ok(path) = std::env::var("MEM_RUNTIME_CASES") else {
        return;
    };
    let data: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(data["label_origin"], "synthetic_specification_agent");
    let split =
        std::env::var("MEM_RUNTIME_SPLIT").unwrap_or_else(|_| "development_calibration".into());
    assert!(matches!(
        split.as_str(),
        "development_calibration" | "held_out"
    ));
    let cases: Vec<_> = data["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| (c["split"] == "held_out") == (split == "held_out"))
        .map(rendered_case)
        .collect();
    assert!(!cases.is_empty());
    let output = std::env::var("MEM_RUNTIME_INPUTS").expect("explicit new output path required");
    let artifact = json!({"format_version":"memory.runtime-model-inputs/v1",
        "label_origin":"synthetic_specification_agent","split":split,
        "case_set_digest":hex::encode(Sha256::digest(serde_json::to_vec(&data).unwrap())),
        "rendering":"production_reindex_and_scoped_rerank_v1","cases":cases});
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)
        .unwrap();
    serde_json::to_writer(&mut file, &artifact).unwrap();
    file.write_all(b"\n").unwrap();
    file.sync_all().unwrap();
}

use crate::memory::retrieval::{provider, tests as selector_fixture};
use memory_protocol::memory::retrieval::{ModelSpace, Recall};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

fn replay_model() -> Model {
    let mut model = super::fixture::local_model(false);
    model.provider = OPENROUTER_PROVIDER.into();
    model.model = OPENROUTER_MODEL.into();
    model.model_revision = OPENROUTER_REVISION.into();
    // Only the fixture adapter exists at this endpoint. It cannot send HTTP.
    model
}
fn replay_space() -> ModelSpace {
    ModelSpace {
        model: "openrouter-voyage:voyageai/voyage-4-large".into(),
        revision: "voyage-4-large.openrouter-contract.v1".into(),
        dimensions: 1024,
        normalization: "l2.v1".into(),
        query_encoding: "voyage.query.v1".into(),
        document_encoding: "voyage.document.v1".into(),
        assignment_revision: 1,
    }
}
struct QueryVector {
    query: String,
    vector: Vec<f64>,
}
#[async_trait::async_trait]
impl provider::Provider for QueryVector {
    fn space(&self) -> ModelSpace {
        replay_space()
    }
    fn cloud(&self) -> bool {
        false
    }
    async fn embed(&self, query: &str) -> std::result::Result<provider::Embedding, ()> {
        assert_eq!(query, self.query, "captured query identity changed");
        Ok(provider::Embedding {
            space: replay_space(),
            vector: self.vector.clone(),
        })
    }
    async fn rerank(
        &self,
        _: &str,
        _: &[provider::Document],
    ) -> std::result::Result<Vec<(String, f32)>, ()> {
        panic!("recorded replay must use the scoped reranker")
    }
}
struct RecordedReranker {
    case_id: String,
    planning: bool,
    replies: Value,
    requests: Arc<Mutex<Vec<Value>>>,
}
#[async_trait::async_trait]
impl Adapter for RecordedReranker {
    fn catalog(&self) -> Vec<adapters::CatalogEntry> {
        let m = replay_model();
        vec![adapters::CatalogEntry {
            model: m.model,
            revision: m.model_revision,
            catalog_revision: m.catalog_revision,
            capability: Capability::Rerank,
            allowed_parameters: vec![],
            endpoints: vec![adapters::Endpoint {
                url: m.endpoint,
                region: m.region,
                placement: m.placement,
            }],
        }]
    }
    fn synthetic_probe(&self, _: &Model) -> Value {
        json!({"query":"Synthetic","documents":[{"id":"probe","text":"Synthetic"}]})
    }
    fn sends(&self, _: &Model, _: &Value) -> bool {
        true
    }
    async fn call(
        &self,
        permit: &crate::memory::ports::Permit<'_>,
        model: &Model,
        _: Option<&crate::memory::providers::credentials::Material>,
        input: &Value,
    ) -> std::result::Result<adapters::Reply, adapters::Failure> {
        assert!(permit.internal);
        let body = wire::payload(model, input).unwrap();
        let key = digest(&body).unwrap();
        let request = request(input).unwrap();
        self.requests
            .lock()
            .unwrap()
            .push(json!({"case_id":self.case_id,
            "request_sha256":key,"body":body,
            "document_ids":request.documents.iter().map(|d| &d.id).collect::<Vec<_>>()}));
        let scores = if self.planning {
            vec![0.5; request.documents.len()]
        } else {
            let recorded = self
                .replies
                .get(&key)
                .expect("uncaptured rerank request; no fallback allowed");
            assert_eq!(recorded["body"], body, "captured request body differs");
            assert_eq!(recorded["result"]["model"], OPENROUTER_MODEL);
            serde_json::from_value::<Vec<f64>>(recorded["result"]["values"].clone()).unwrap()
        };
        assert_eq!(scores.len(), request.documents.len());
        assert!(scores
            .iter()
            .all(|v| v.is_finite() && (0.0..=1.0).contains(v)));
        Ok(adapters::Reply {
            value: json!({"scores":request.documents.iter().zip(scores)
                .map(|(d,score)| json!({"id":d.id,"score":score})).collect::<Vec<_>>()}),
            observed_model: model.model.clone(),
            billed_tokens: None,
            observed_revision: model.model_revision.clone(),
            cost: Cost::Observed { microusd: 0 },
        })
    }
}

fn write_artifact(path: &str, value: &Value) {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .unwrap();
    serde_json::to_writer(&mut file, value).unwrap();
    file.write_all(b"\n").unwrap();
    file.sync_all().unwrap();
}

/// Optional recorded-model study. No HTTP adapter is constructed. The normal
/// full suite covers the renderer; dedicated smoke/replay checks supply a cache.
#[tokio::test]
async fn recorded_models_replay_scoped_selector() {
    if let Ok(cache_path) = std::env::var("MEM_RUNTIME_CACHE") {
        let cache: Value = serde_json::from_slice(&std::fs::read(cache_path).unwrap()).unwrap();
        let data: Value = serde_json::from_slice(
            &std::fs::read(std::env::var("MEM_RUNTIME_CASES").unwrap()).unwrap(),
        )
        .unwrap();
        let mode = std::env::var("MEM_RUNTIME_MODE").unwrap_or_else(|_| "replay".into());
        assert!(matches!(mode.as_str(), "plan" | "replay"));
        let artifact = run_recorded_selector(&data, &cache, mode == "plan").await;
        write_artifact(&std::env::var("MEM_RUNTIME_OUTPUT").unwrap(), &artifact);
        return;
    }
    // Full validation exercises both collection and replay with controlled
    // synthetic values; this mode cannot be mistaken for provider evidence.
    let data: Value = serde_json::from_str(include_str!(
        "../../../../../../../scripts/dev/memory-evaluation/synthetic-v1.json"
    ))
    .unwrap();
    let vector = std::iter::once(1.0)
        .chain(std::iter::repeat_n(0.0, 1023))
        .collect::<Vec<_>>();
    let mut cases = json!({});
    for case in data["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["split"] != "held_out")
    {
        let rendered = rendered_case(case);
        let mut documents = json!({});
        for doc in rendered["documents"].as_array().unwrap() {
            documents[doc["id"].as_str().unwrap()] =
                json!({"vector":vector,"embedding_text":doc["embedding_text"]});
        }
        cases[case["id"].as_str().unwrap()] = json!({"query":case["query"],"query_vector":vector,
            "evidence_digest":case["evidence_digest"],"documents":documents});
    }
    let mut cache = json!({"format_version":"memory.runtime-model-cache/v1",
        "origin":"synthetic_fake_transport_smoke","split":"development_calibration",
        "case_set_digest":hex::encode(Sha256::digest(serde_json::to_vec(&data).unwrap())),
        "cases":cases,"rerank_replies":{}});
    let plan = run_recorded_selector(&data, &cache, true).await;
    assert!(
        !plan["requests"].as_array().unwrap().is_empty(),
        "scoped adapter was never exercised"
    );
    for request in plan["requests"].as_array().unwrap() {
        let count = request["body"]["documents"].as_array().unwrap().len();
        cache["rerank_replies"][request["request_sha256"].as_str().unwrap()] = json!({"body":request["body"],
            "result":{"model":OPENROUTER_MODEL,"values":(0..count).map(|i| if i==0 {0.9} else {0.1}).collect::<Vec<_>>()}});
    }
    let replay = run_recorded_selector(&data, &cache, false).await;
    for variant in ["baseline", "candidate"] {
        assert_eq!(
            replay["variants"][variant].as_array().unwrap().len(),
            cases.as_object().unwrap().len()
        );
    }
}

async fn run_recorded_selector(data: &Value, cache: &Value, planning: bool) -> Value {
    assert_eq!(cache["format_version"], "memory.runtime-model-cache/v1");
    assert!(matches!(
        cache["origin"].as_str(),
        Some("provider_capture" | "synthetic_fake_transport_smoke")
    ));
    assert_eq!(data["label_origin"], "synthetic_specification_agent");
    assert_eq!(
        cache["case_set_digest"],
        hex::encode(Sha256::digest(serde_json::to_vec(data).unwrap()))
    );
    let split = cache["split"].as_str().unwrap();
    assert!(matches!(split, "development_calibration" | "held_out"));
    let (pool, scratch) = crate::db::scratch::ScratchDatabase::migrated("recordedmodels").await;
    let requests = Arc::new(Mutex::new(Vec::new()));
    let mut variants = json!({});
    for variant in ["baseline", "candidate"] {
        let mut observations = Vec::new();
        for case in data["cases"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| (c["split"] == "held_out") == (split == "held_out"))
        {
            let mut f = selector_fixture::empty_fixture_with_pool(pool.clone()).await;
            if case["project"] == "global" {
                f.scope.scope_type = "global_user".into();
                f.scope.repository_id = None;
                f.record.scope_type = "global_user".into();
                f.record.applicability = domain::Applicability::OwnerPreference;
                sqlx::query("UPDATE memory_facade_bindings SET scope_type='global_user',repository_id=NULL WHERE id=$1")
                    .bind(f.scope.binding_id).execute(&pool).await.unwrap();
            }
            let mut records = Vec::new();
            for doc in case["documents"].as_array().unwrap() {
                let mut record = f.record.clone();
                record.id = doc["id"].as_str().unwrap().into();
                record.lineage_id = Uuid::new_v4();
                record.aliases.clear();
                record.title = doc["text"].as_str().unwrap().into();
                record.summary.clear();
                record.content = record.title.clone();
                if doc["current"] == false {
                    record.valid_until = Some("2026-09-01T00:00:00Z".into());
                }
                if doc["scope"] == "other_project" {
                    let mut other = selector_fixture::empty_fixture_with_pool(pool.clone()).await;
                    other.scope.tenant_id = f.scope.tenant_id;
                    other.scope.authority_id = f.scope.authority_id;
                    other.scope.installation_id = f.scope.installation_id;
                    sqlx::query("UPDATE memory_facade_bindings SET account_id=$2 WHERE id=$1")
                        .bind(other.scope.binding_id)
                        .bind(f.scope.tenant_id)
                        .execute(&pool)
                        .await
                        .unwrap();
                    record.applicability = domain::Applicability::Project {
                        repository_id: other.scope.repository_id.unwrap(),
                    };
                    selector_fixture::import(&other, vec![selector_fixture::version(record)])
                        .await
                        .unwrap();
                } else {
                    records.push(selector_fixture::version(record));
                }
            }
            selector_fixture::import(&f, records).await.unwrap();
            let captured = &cache["cases"][case["id"].as_str().unwrap()];
            assert_eq!(captured["query"], case["query"]);
            assert_eq!(captured["evidence_digest"], case["evidence_digest"]);
            sqlx::query("INSERT INTO memory_retrieval_config(binding_id,model_space,provider_allowed) VALUES($1,$2,true)")
                .bind(f.scope.binding_id).bind(json!(replay_space())).execute(&pool).await.unwrap();
            for doc in case["documents"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|d| d["current"] == true && d["scope"] != "other_project")
            {
                let mut rendered_record = f.record.clone();
                rendered_record.title = doc["text"].as_str().unwrap().into();
                rendered_record.summary.clear();
                rendered_record.content = rendered_record.title.clone();
                assert_eq!(
                    captured["documents"][doc["id"].as_str().unwrap()]["embedding_text"],
                    crate::memory::jobs::reindex::evaluation_document_text(&rendered_record)
                );
                let vector: Vec<f64> = serde_json::from_value(
                    captured["documents"][doc["id"].as_str().unwrap()]["vector"].clone(),
                )
                .unwrap();
                assert_eq!(vector.len(), 1024);
                assert!(vector.iter().all(|v| v.is_finite()));
                sqlx::query("INSERT INTO memory_retrieval_vectors(tenant_id,item_id,item_revision,model_space,embedding) VALUES($1,$2,1,$3,$4)")
                    .bind(f.scope.tenant_id).bind(doc["id"].as_str().unwrap()).bind(json!(replay_space())).bind(vector)
                    .execute(&pool).await.unwrap();
            }
            if variant == "candidate" {
                let model = replay_model();
                let policy = json!({"cloud_allowed":false,"endpoints":[model.endpoint],"regions":["fixture-local"],
                    "sensitivities":["normal","internal"],"diagnostic_body_capture":false,
                    "limits":{"requests_per_hour":1000,"concurrency":4,"spend_microusd_per_hour":1000,"max_attempts":1,"timeout_ms":600}});
                for scope_id in [f.scope.tenant_id, f.scope.binding_id] {
                    sqlx::query("INSERT INTO memory_provider_policies(tenant_id,scope_id,policy) VALUES($1,$2,$3)")
                        .bind(f.scope.tenant_id).bind(scope_id).bind(&policy).execute(&pool).await.unwrap();
                }
                sqlx::query("INSERT INTO memory_provider_assignments(binding_id,surface,active_revision,active,active_health,active_checked_at) VALUES($1,'memory.rerank',1,$2,'ready',clock_timestamp())")
                    .bind(f.scope.binding_id).bind(json!({"state":"model","selection":model})).execute(&pool).await.unwrap();
                let adapter = Arc::new(RecordedReranker {
                    case_id: case["id"].as_str().unwrap().into(),
                    planning,
                    replies: cache["rerank_replies"].clone(),
                    requests: requests.clone(),
                });
                let adapters: BTreeMap<String, Arc<dyn Adapter>> =
                    BTreeMap::from([(OPENROUTER_PROVIDER.into(), adapter as Arc<dyn Adapter>)]);
                let providers = Providers::new(
                    pool.clone(),
                    AuthoritySelection::OwnedFixture,
                    Arc::new(crate::memory::providers::credentials::Custody::fixture()),
                    adapters,
                );
                f.retrieval.provider = Some(Arc::new(super::super::retrieval::RetrievalProvider {
                    rerank: Rerank::new(pool.clone(), AuthoritySelection::OwnedFixture, providers),
                    embedding: Some(Arc::new(QueryVector {
                        query: case["query"].as_str().unwrap().into(),
                        vector: serde_json::from_value(captured["query_vector"].clone()).unwrap(),
                    })),
                    space: replay_space(),
                }));
            }
            let query = Recall {
                query: case["query"].as_str().unwrap().into(),
                as_of: Some("2026-10-24T00:00:00Z".into()),
                ..selector_fixture::query()
            };
            let result = f
                .retrieval
                .recorded_fixture_evaluate(&f.scope, &f.fence, query)
                .await
                .unwrap();
            if !planning && variant == "candidate" {
                // Missing cache/latency/assignment failures cannot masquerade as
                // measured abstention or model-quality evidence.
                assert!(
                    result["degradation"].is_null(),
                    "recorded model replay degraded"
                );
            }
            let mut stages = json!({});
            for stage in ["lexical", "semantic", "hybrid", "reranked", "delivered"] {
                stages[stage] = result["evaluation_trace"][stage].clone();
                for doc in case["documents"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|d| d["scope"] == "other_project" || d["current"] == false)
                {
                    assert!(!stages[stage]
                        .as_array()
                        .is_some_and(|ids| ids.contains(&doc["id"])));
                }
            }
            let bytes: usize = result["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| {
                    ["title", "summary", "content"]
                        .iter()
                        .map(|k| item[k].as_str().unwrap_or("").len())
                        .sum::<usize>()
                })
                .sum();
            observations.push(json!({"case_id":case["id"],"evidence_digest":case["evidence_digest"],"stages":stages,
                "delivered_bytes":bytes,"latency_ms":result["evaluation_trace"]["latency_ms"]["total"],
                "stage_latency_ms":result["evaluation_trace"]["latency_ms"]}));
        }
        variants[variant] = json!(observations);
    }
    let artifact = if planning {
        json!({"format_version":"memory.runtime-requests/v1","case_set_digest":cache["case_set_digest"],
            "release":env!("MEMORY_BUILD_COMMIT"),"build_dirty":env!("MEMORY_BUILD_DIRTY")=="true",
            "requests":*requests.lock().unwrap()})
    } else {
        json!({"format_version":"memory.observations/v1","release":env!("MEMORY_BUILD_COMMIT"),
            "build_dirty":env!("MEMORY_BUILD_DIRTY")=="true","build":crate::memory::retrieval::BUILD,
            "case_set_digest":cache["case_set_digest"],"corpus_digest":data["corpus_revision"],
            "model_space":replay_space(),"as_of":"2026-10-24T00:00:00Z","source_revision":"fixture-import/v1",
            "recorded_models":{"origin":cache["origin"],"embedding":"voyageai/voyage-4-large","reranker":"voyageai/rerank-3",
                "cache_digest":hex::encode(Sha256::digest(serde_json::to_vec(&cache).unwrap()))},"variants":variants})
    };
    drop(pool);
    drop(scratch);
    artifact
}
