//! Frozen MEM119 synthetic cases; no real model, private corpus or live services.
use super::*;
use crate::memory::retrieval::provider::Provider;
use crate::memory::{
    graph::connections,
    retrieval::{provider, Purpose as RecallPurpose, Retrieval},
};
use memory_protocol::memory::retrieval::{Budget, ModelSpace, Recall};
use sha2::{Digest, Sha256};
mod safety;

const CASES: &str =
    include_str!("../../../../../../scripts/dev/memory-evaluation/mem119-connections-v1.json");

fn corpus() -> Value {
    serde_json::from_str(CASES).unwrap()
}
async fn prepare(f: &Fixture) -> Vec<SourceRef> {
    let mut sources = Vec::new();
    for doc in corpus()["documents"].as_array().unwrap() {
        let mut record = f.record.clone();
        record.id = doc["id"].as_str().unwrap().into();
        record.lineage_id = Uuid::new_v4();
        record.title = "Synthetic connection statement".into();
        record.summary = "Source assertion, not independently confirmed.".into();
        record.content = doc["text"].as_str().unwrap().into();
        let source = f
            .add_session(record, doc["session"].as_str().unwrap())
            .await;
        let mut reference = f.reference.clone();
        reference.sources = vec![source.clone()];
        let names: Vec<_> = doc["names"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_str().unwrap())
            .collect();
        f.seed(&reference, &names).await;
        sources.push(source);
    }
    sources
}
fn query(text: &str) -> Recall {
    Recall {
        query: text.into(),
        budget: Budget {
            max_items: Some(8),
            max_tokens: Some(4000),
            max_chars: Some(16000),
            relevance_threshold: Some(0.55),
        },
        ..Default::default()
    }
}
fn retrieval(f: &Fixture) -> Retrieval {
    Retrieval {
        store: f.graph.store.clone(),
        provider: None,
    }
}
async fn graph(f: &Fixture, text: &str) -> Value {
    connections::evaluate(&retrieval(f), &f.scope, &f.fence, query(text))
        .await
        .unwrap()
}
fn ids(value: &Value) -> BTreeSet<String> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap().to_owned())
        .collect()
}
struct Fake;
#[async_trait::async_trait]
impl provider::Provider for Fake {
    fn space(&self) -> ModelSpace {
        ModelSpace {
            model: "fixture".into(),
            revision: "mem119-v1".into(),
            dimensions: 2,
            normalization: "unit".into(),
            query_encoding: "query".into(),
            document_encoding: "document".into(),
            assignment_revision: 1,
        }
    }
    fn cloud(&self) -> bool {
        false
    }
    async fn embed(&self, _: &str) -> std::result::Result<provider::Embedding, ()> {
        Ok(provider::Embedding {
            space: self.space(),
            vector: vec![1.0, 0.0],
        })
    }
    async fn rerank(
        &self,
        query: &str,
        docs: &[provider::Document],
    ) -> std::result::Result<Vec<(String, f32)>, ()> {
        Ok(docs
            .iter()
            .map(|d| {
                (
                    d.id.clone(),
                    crate::memory::retrieval::rank::memory_text_relevance_score(
                        query, &d.title, &d.summary, &d.content,
                    ),
                )
            })
            .collect())
    }
}

#[tokio::test]
async fn mem119_frozen_preselection_ablation() {
    if skip() {
        return;
    }
    let f = fixture().await;
    let sources = prepare(&f).await;
    let data = corpus();
    let digest = hex::encode(Sha256::digest(CASES.as_bytes()));
    assert_eq!(
        digest, "c332742dcc13aae763b87816ef0656b411c519af6d963e9eef26184dc38d5d33",
        "frozen cases changed: version and preregister a new run"
    );
    let mut runs = Vec::new();
    let mut relationship_precision = json!(null);
    for hybrid in [false, true] {
        let mut r = retrieval(&f);
        if hybrid {
            r.provider = Some(Arc::new(Fake));
            sqlx::query("INSERT INTO memory_retrieval_config(binding_id,model_space,provider_allowed) VALUES($1,$2,true)")
                .bind(f.scope.binding_id).bind(json!(Fake.space())).execute(&f.pool).await.unwrap();
            // Deterministic vectors have no semantic quality claim; complete index.
            for source in &sources {
                sqlx::query("INSERT INTO memory_retrieval_vectors(tenant_id,item_id,item_revision,model_space,embedding) VALUES($1,$2,$3,$4,ARRAY[1.0,0.0]::double precision[])")
                    .bind(f.scope.tenant_id).bind(&source.id).bind(source.revision).bind(json!(Fake.space())).execute(&f.pool).await.unwrap();
            }
        }
        for case in data["cases"].as_array().unwrap() {
            let q = query(case["query"].as_str().unwrap());
            let off = r
                .recall_for(
                    &f.scope,
                    &f.fence,
                    q.clone(),
                    false,
                    RecallPurpose::Evaluation,
                )
                .await
                .unwrap();
            let on = connections::evaluate(&r, &f.scope, &f.fence, q)
                .await
                .unwrap();
            let relevant = ids(&case["relevant"]);
            let baseline = ids(&off["evaluation_trace"]["hybrid"]);
            let candidate = ids(&on["evaluation_trace"]["hybrid"]);
            assert!(
                baseline.is_subset(&candidate),
                "baseline candidate leg lost"
            );
            let before = ids(&off["memory_item_ids"]);
            let after = ids(&on["memory_item_ids"]);
            let trace = &on["connection_trace"];
            if case["id"] == "upload-chain" {
                let links = trace["extracted_links"].as_array().unwrap();
                let expected: Vec<_> = data["documents"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|d| !d["expected_kind"].is_null())
                    .collect();
                assert_eq!(links.len(), expected.len());
                relationship_precision = json!({"numerator":links.iter().filter(|link| expected.iter().any(|d| d["id"] == link["source_id"] && d["expected_kind"] == link["kind"])).count(),"denominator":links.len(),"expected":expected.len()});
                for link in links {
                    assert!(expected.iter().any(
                        |d| d["id"] == link["source_id"] && d["expected_kind"] == link["kind"]
                    ));
                    assert_eq!(link["trust_tier"], "derived_untrusted");
                }
                assert!(trace["citations"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|c| c["link"]["source_id"] == "mem_conn_merged"));
                if !hybrid {
                    assert!(ids(&trace["added"]).contains("mem_conn_merged"));
                }
            }
            runs.push(json!({"case":case["id"],"provider":if hybrid {"fake_hybrid"} else {"lexical_only"},
                "relevant":relevant,"baseline_candidates":baseline,"graph_candidates":candidate,
                "baseline_delivered":before,"graph_delivered":after,
                "candidate_hits":[baseline.intersection(&relevant).count(),candidate.intersection(&relevant).count()],
                "delivered_hits":[before.intersection(&relevant).count(),after.intersection(&relevant).count()],
                "task_evidence_complete":[!relevant.is_empty() && relevant.is_subset(&before),!relevant.is_empty() && relevant.is_subset(&after)],
                "trace":trace,"baseline_latency_ms":off["evaluation_trace"]["latency_ms"],
                "graph_latency_ms":on["evaluation_trace"]["latency_ms"],
                "delivered_bytes":[serde_json::to_vec(&off["items"]).unwrap().len(),serde_json::to_vec(&on["items"]).unwrap().len()]}));
        }
    }
    let report = json!({"schema":"memory.connections.report/v1","case_sha256":digest,
        "base":"6e2dc954","label_origin":"synthetic_specification_agent","relationship_precision":relationship_precision,
        "runs":runs,"real_model_evidence":false,"serving":"inactive","reason":"No independently frozen real semantic/reranker evidence; fake providers test plumbing only.",
        "cost":{"paid_calls":0,"extraction_model_calls":0,"caps":{"source_records":128,"depth":3,"nodes":16,"edges":32,"added_candidates":8}},
        "limitations":["Controlled-language extraction only","Synthetic labels are not owner reviews","Evidence completeness is a proxy, not task success","Elapsed fixture timing is not a production latency claim"]});
    if let Ok(path) = std::env::var("MEM119_REPORT") {
        std::fs::write(path, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
    }
    println!(
        "MEM119 synthetic ablation: {} case/arm observations; serving inactive",
        report["runs"].as_array().unwrap().len()
    );
}
