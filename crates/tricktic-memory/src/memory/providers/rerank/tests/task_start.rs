//! EX-170: a task start delivers only what the configured reranker scored.
use super::{fixture::*, *};
use crate::memory::retrieval::{provider, Retrieval};
use memory_protocol::memory::retrieval::{ModelSpace, Recall};
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// Every stored memory is as similar to the query as a vector can be, so
/// similarity alone would deliver all of them.
struct Identical(ModelSpace);
#[async_trait::async_trait]
impl provider::Provider for Identical {
    fn space(&self) -> ModelSpace {
        self.0.clone()
    }
    fn cloud(&self) -> bool {
        false
    }
    async fn embed(&self, _: &str) -> std::result::Result<provider::Embedding, ()> {
        Ok(provider::Embedding {
            space: self.0.clone(),
            vector: vec![1.0, 0.0],
        })
    }
    async fn rerank(
        &self,
        _: &str,
        _: &[provider::Document],
    ) -> std::result::Result<Vec<(String, f32)>, ()> {
        Err(())
    }
}

#[tokio::test]
async fn task_start_delivers_only_reranked_memories_and_nothing_when_the_reranker_fails() {
    // Two more candidates than the reranker scores in one call.
    let f = Fixture::controlled_candidates(false, MAX_CANDIDATES + 2).await;
    f.configure().await;
    let space = ModelSpace {
        model: "openrouter-voyage:voyageai/voyage-4-large".into(),
        revision: "controlled-test".into(),
        dimensions: 2,
        normalization: "unit".into(),
        query_encoding: "query".into(),
        document_encoding: "document".into(),
        assignment_revision: 1,
    };
    sqlx::query("INSERT INTO memory_retrieval_config(binding_id,model_space,provider_allowed) VALUES($1,$2,true)")
        .bind(f.scope.binding_id).bind(json!(space)).execute(&f.pool).await.unwrap();
    for r in &f.records {
        sqlx::query("INSERT INTO memory_retrieval_vectors(tenant_id,item_id,item_revision,model_space,embedding) VALUES($1,$2,1,$3,ARRAY[1.0,0.0]::double precision[])")
            .bind(f.scope.tenant_id).bind(&r.id).bind(json!(space)).execute(&f.pool).await.unwrap();
    }
    let retrieval = Retrieval {
        store: f.service.store.clone(),
        provider: Some(Arc::new(super::super::retrieval::RetrievalProvider {
            rerank: f.service.clone(),
            embedding: Some(Arc::new(Identical(space.clone()))),
            space,
        })),
    };
    let observations = [(true, 0.8), (true, 0.9), (false, 0.1), (false, 0.2)]
        .into_iter()
        .enumerate()
        .map(|(i, (expected, score))| CalibrationObservation {
            case_id: format!("controlled-{i}"),
            expected,
            score,
            latency_ms: 1,
        })
        .collect();
    f.ok(
        "POST",
        "/calibrations",
        0,
        json!(CalibrationRequest {
            model: local_model(false),
            fixture_sha256: "d".repeat(64),
            fixture_revision: "task-start-rule".into(),
            observations,
        }),
    )
    .await;
    let task_start = |phase: &str| Recall {
        query: format!("Synthetic deploy {phase}"),
        automatic: true,
        query_source: Some("task_start".into()),
        ..Default::default()
    };

    // The reranker answers: it scores one candidate above its operating point.
    f.fake.behavior.store(0, Ordering::SeqCst);
    let scored = retrieval
        .recall(&f.scope, &f.fence, task_start("scored"), true)
        .await
        .unwrap();
    assert_eq!(scored["reranking"]["applied"], true);
    assert_eq!(
        scored["memory_item_ids"].as_array().unwrap().len(),
        1,
        "only the memory the reranker accepted: {}",
        scored["memory_item_ids"]
    );
    // Without the rule the two candidates the reranker never saw would be
    // delivered too: their similarity (1.0) is above every floor.
    let score = scored["items"][0]["relevance_score"].as_f64().unwrap();
    assert!((score - 0.9).abs() < 0.001, "{score}");
    // EX-215: the reranker is asked the task itself as a question, without
    // the client's labelled lines; the report says so.
    assert_eq!(scored["reranking"]["query"], "task-question/v1");
    let (asked_query, candidates) = f.fake.requests.lock().unwrap().last().cloned().unwrap();
    assert_eq!(candidates, 33);
    assert!(
        asked_query.starts_with("Which lessons, rules or gotchas from earlier work apply")
            && asked_query.ends_with("Task: Synthetic deploy scored"),
        "{asked_query}"
    );

    // The reranker is configured and fails: EX-203, only the most similar
    // memories above the strict bar arrive, at most two, marked as such.
    f.fake.behavior.store(2, Ordering::SeqCst);
    let failed = retrieval
        .recall(&f.scope, &f.fence, task_start("failed"), true)
        .await
        .unwrap();
    assert_eq!(failed["reranking"]["applied"], false);
    use crate::memory::retrieval::automatic::{FALLBACK_ITEMS, FALLBACK_RULE, FALLBACK_SIMILARITY};
    let shown = failed["items"].as_array().unwrap();
    assert!(
        !shown.is_empty() && shown.len() <= FALLBACK_ITEMS,
        "{shown:?}"
    );
    assert!(shown.iter().all(|i| i["admission"] == FALLBACK_RULE
        && i["semantic_similarity_score"].as_f64().unwrap() >= f64::from(FALLBACK_SIMILARITY)));

    // An asked lookup keeps its fallback during the same outage.
    let asked = retrieval
        .recall(
            &f.scope,
            &f.fence,
            Recall {
                query: "Synthetic deploy asked".into(),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    assert!(!asked["memory_item_ids"].as_array().unwrap().is_empty());

    // An asked lookup's reranker reads the question as it was asked.
    f.fake.behavior.store(0, Ordering::SeqCst);
    let asked = retrieval
        .recall(
            &f.scope,
            &f.fence,
            Recall {
                query: "Synthetic deploy question".into(),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    assert_eq!(asked["reranking"]["applied"], true);
    assert!(asked["reranking"]["query"].is_null());
    let (query, candidates) = f.fake.requests.lock().unwrap().last().cloned().unwrap();
    assert_eq!(query, "Synthetic deploy question");
    assert_eq!(candidates, 24);
}
