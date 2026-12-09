use super::{fixture::*, *};
use crate::memory::retrieval::{provider, Retrieval};
use memory_protocol::memory::retrieval::{Budget, ModelSpace, Recall};
use std::{collections::BTreeSet, sync::atomic::Ordering, sync::Arc};

struct Embedding(ModelSpace);
#[async_trait::async_trait]
impl provider::Provider for Embedding {
    fn space(&self) -> ModelSpace {
        self.0.clone()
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
        _: &str,
        _: &[provider::Document],
    ) -> std::result::Result<Vec<(String, f32)>, ()> {
        panic!("the scoped fake reranker must handle ranking")
    }
}

fn ids(reply: &Value) -> BTreeSet<String> {
    reply["memory_item_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap().to_owned())
        .collect()
}

async fn setup(semantic: bool) -> (Fixture, Retrieval) {
    let f = Fixture::controlled_candidates(false, 30).await;
    f.configure().await;
    // Fixture-only calibration matches the deployed reference cutoff without
    // changing its model assignment or calling any real provider.
    sqlx::query(
        "INSERT INTO memory_rerank_calibrations(id,binding_id,model,evidence) VALUES(gen_random_uuid(),$1,$2,$3)",
    )
    .bind(f.scope.binding_id)
    .bind(json!(local_model(false)))
    .bind(json!({"metrics":{"threshold":0.75}}))
    .execute(&f.pool)
    .await
    .unwrap();
    if !semantic {
        let retrieval = f.retrieval();
        return (f, retrieval);
    }
    let space = ModelSpace {
        model: "openrouter-voyage:voyageai/voyage-4-large".into(),
        revision: "mem177-fixture".into(),
        dimensions: 2,
        normalization: "unit".into(),
        query_encoding: "query".into(),
        document_encoding: "document".into(),
        assignment_revision: 1,
    };
    sqlx::query("INSERT INTO memory_retrieval_config(binding_id,model_space,provider_allowed) VALUES($1,$2,true)")
        .bind(f.scope.binding_id).bind(json!(space)).execute(&f.pool).await.unwrap();
    for (i, record) in f.records.iter().enumerate() {
        let cosine = 0.62 - i as f64 * 0.013;
        let vector = vec![cosine, (1.0 - cosine * cosine).sqrt()];
        sqlx::query("INSERT INTO memory_retrieval_vectors(tenant_id,item_id,item_revision,model_space,embedding) VALUES($1,$2,1,$3,$4)")
            .bind(f.scope.tenant_id).bind(&record.id).bind(json!(space)).bind(vector)
            .execute(&f.pool).await.unwrap();
    }
    let retrieval = Retrieval {
        store: f.service.store.clone(),
        provider: Some(Arc::new(super::super::retrieval::RetrievalProvider {
            rerank: f.service.clone(),
            embedding: Some(Arc::new(Embedding(space.clone()))),
            space,
        })),
    };
    (f, retrieval)
}

#[tokio::test]
/// EX-183: when the reranker answers, half of the item budget keeps the
/// earlier order and the other half goes to the memories it scored best among
/// the rest. A timeout keeps the earlier order, so its set equals the set with
/// reranking switched off.
async fn mem183_half_the_budget_goes_to_the_rerankers_best_and_a_timeout_keeps_the_order() {
    for semantic in [true, false] {
        let (f, retrieval) = setup(semantic).await;
        for (max_items, max_chars) in [(1, 40000), (4, 40000), (30, 40000), (30, 400)] {
            let q = Recall {
                query: "Synthetic deploy 0".into(),
                include_content: true,
                budget: Budget {
                    max_items: Some(max_items),
                    max_chars: Some(max_chars),
                    ..Default::default()
                },
                ..Default::default()
            };
            let disabled = retrieval
                .recall(
                    &f.scope,
                    &f.fence,
                    Recall {
                        rerank: Some(json!({"enabled":false})),
                        ..q.clone()
                    },
                    false,
                )
                .await
                .unwrap();
            assert_eq!(disabled["memory_item_ids"][0], f.records[0].id);
            f.fake.behavior.store(9, Ordering::SeqCst);
            let answered = retrieval
                .recall(&f.scope, &f.fence, q.clone(), false)
                .await
                .unwrap();
            assert_eq!(answered["reranking"]["applied"], true);
            assert_eq!(answered["reranking"]["threshold"], 0.75);
            assert_eq!(
                answered["reranking"]["recall_policy"],
                "reranked_half_budget_deliberate/v2"
            );
            // With room for every item's text, the memory the reranker scored best
            // (0.7) is returned and shown first.
            let best = answered["items"][0].clone();
            if max_chars == 40000 {
                assert!(
                    best["rerank_score"]
                        .as_f64()
                        .is_some_and(|s| (s - 0.7).abs() < 0.001),
                    "max_items={max_items} {best}"
                );
            }
            if max_items == 1 {
                // Half of one item is none: the reranker's best is the answer.
                assert_eq!(answered["memory_item_ids"], json!([best["id"]]));
            }
            if max_items == 4 {
                // The earlier first two, then the reranker's best, then the earlier
                // order (the other scores tie).
                let earlier = disabled["memory_item_ids"].as_array().unwrap();
                let mut expected = earlier[..2].to_vec();
                if !expected.contains(&best["id"]) {
                    expected.push(best["id"].clone());
                }
                for id in earlier {
                    if expected.len() < 4 && !expected.contains(id) {
                        expected.push(id.clone());
                    }
                }
                let expected: BTreeSet<String> = expected
                    .iter()
                    .map(|v| v.as_str().unwrap().to_owned())
                    .collect();
                assert_eq!(ids(&answered), expected);
            }
            let items = answered["items"].as_array().unwrap();
            let mut unscored = false;
            let mut previous = f64::INFINITY;
            for (i, item) in items.iter().enumerate() {
                assert_eq!(item["rank"], i + 1);
                if let Some(score) = item["rerank_score"].as_f64() {
                    assert!(
                        !unscored,
                        "unscored filler must not outrank scored candidates"
                    );
                    assert!(score < 0.75 && score <= previous);
                    previous = score;
                } else {
                    unscored = true;
                }
            }
            if max_items == 30 && max_chars == 40000 {
                assert_eq!(items.len(), 30);
                assert_eq!(
                    items
                        .iter()
                        .filter(|i| !i["rerank_score"].is_null())
                        .count(),
                    24
                );
            }
            let repeated = retrieval
                .recall(&f.scope, &f.fence, q.clone(), false)
                .await
                .unwrap();
            assert_eq!(repeated["cache_hit"], true);
            assert_eq!(repeated["memory_item_ids"], answered["memory_item_ids"]);
            sqlx::query("DELETE FROM memory_retrieval_cache WHERE binding_id=$1")
                .bind(f.scope.binding_id)
                .execute(&f.pool)
                .await
                .unwrap();
            // A pending fake future is cancelled by the real stage deadline;
            // no sleeps or host-speed assertions are used for synchronization.
            f.fake.behavior.store(6, Ordering::SeqCst);
            let timed_out = retrieval
                .recall(&f.scope, &f.fence, q, false)
                .await
                .unwrap();
            assert_eq!(timed_out["reranking"]["applied"], false);
            assert!(timed_out["reranking"]["attempts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|attempt| attempt["failure"]["class"] == "timeout"));
            if semantic {
                assert_eq!(
                    timed_out["degradation"]["reason"],
                    "latency_budget_exceeded"
                );
            } else {
                // The earlier embedding outage remains the primary degradation.
                assert_eq!(timed_out["degradation"]["stage"], "embedding");
            }
            assert_eq!(timed_out["memory_item_ids"], disabled["memory_item_ids"]);
            // Under a short text budget the order decides which item gets the
            // text, so the texts are compared only where every item fits whole.
            for item in items.iter().filter(|_| max_chars == 40000) {
                let Some(same) = timed_out["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|v| v["id"] == item["id"])
                else {
                    continue;
                };
                for field in ["title", "summary", "content", "sources", "relevance_score"] {
                    assert_eq!(
                        item[field], same[field],
                        "budgeted {field} changed on timeout"
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn mem177_automatic_still_rejects_the_calibrated_prefix() {
    let (f, retrieval) = setup(true).await;
    f.fake.behavior.store(9, Ordering::SeqCst);
    let reply = retrieval
        .recall(
            &f.scope,
            &f.fence,
            Recall {
                query: "Synthetic deploy 0".into(),
                query_source: Some("task_start".into()),
                ..Default::default()
            },
            true,
        )
        .await
        .unwrap();
    assert_eq!(reply["reranking"]["applied"], true);
    assert!(reply["reranking"]["recall_policy"].is_null());
    assert!(!ids(&reply).contains(&f.records[0].id));
    assert!(reply["items"].as_array().unwrap().len() <= 3);
}
