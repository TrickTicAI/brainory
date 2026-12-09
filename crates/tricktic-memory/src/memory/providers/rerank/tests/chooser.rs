//! EX-185: the owner's task-start chooser picks among the floor's candidates.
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

use crate::memory::retrieval::chooser::TEST_ANSWER;

async fn setup() -> (Fixture, Retrieval) {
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
    f.fake.behavior.store(0, Ordering::SeqCst);
    (f, retrieval)
}

fn task_start(phase: &str) -> Recall {
    Recall {
        query: format!("Synthetic deploy {phase}"),
        automatic: true,
        chooser_excerpt: true,
        query_source: Some("task_start".into()),
        ..Default::default()
    }
}

fn ids(reply: &Value) -> Vec<String> {
    reply["memory_item_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect()
}

async fn with(answer: Value, retrieval: &Retrieval, f: &Fixture, phase: &str) -> Value {
    TEST_ANSWER
        .scope(answer, async {
            retrieval
                .recall(&f.scope, &f.fence, task_start(phase), true)
                .await
                .unwrap()
        })
        .await
}

#[tokio::test]
async fn mem185_off_by_default_then_the_model_picks_among_the_floors_candidates() {
    let (f, retrieval) = setup().await;
    let all: Vec<String> = f.records.iter().map(|r| r.id.clone()).collect();
    let finish = |ids: &[String]| json!({ "use": ids });

    // Off: the floor delivers the one memory scored above it, whatever the model would say.
    let floor = with(finish(&all), &retrieval, &f, "off").await;
    let best = ids(&floor);
    // EX-203: every task start shows the whole lesson, content included.
    assert!(floor["items"]
        .to_string()
        .contains("Synthetic durable fact"));
    assert_eq!(best.len(), 1, "{}", floor["memory_item_ids"]);

    assert_eq!(retrieval.chooser_extra(&f.scope, &f.fence).await, 0);
    sqlx::query(
        "INSERT INTO memory_task_start_chooser_settings(binding_id,enabled) VALUES($1,true)",
    )
    .bind(f.scope.binding_id)
    .execute(&f.pool)
    .await
    .unwrap();
    assert_eq!(
        retrieval.chooser_extra(&f.scope, &f.fence).await,
        crate::memory::retrieval::chooser::EXTRA_MS,
        "the owner's switch gives a task start more time"
    );

    // Chosen: memories the floor rejected are delivered, the floor's own pick is not.
    let others: Vec<String> = all
        .iter()
        .filter(|id| !best.contains(id))
        .cloned()
        .collect();
    let chosen = with(finish(&others), &retrieval, &f, "chosen").await;
    let got = ids(&chosen);
    assert_eq!(got.len(), 3, "at most three: {got:?}");
    assert!(got.iter().all(|id| others.contains(id)), "{got:?}");

    for item in chosen["items"].as_array().unwrap() {
        assert!(item["injection_text"]
            .as_str()
            .unwrap()
            .contains("Synthetic durable fact"));
        assert!(item["content"].is_null());
    }
    // The same chosen rows for a caller without the opt-in (EX-203: whole lessons too).
    let legacy = TEST_ANSWER
        .scope(
            finish(&others),
            retrieval.recall(
                &f.scope,
                &f.fence,
                Recall {
                    chooser_excerpt: false,
                    ..task_start("chosen")
                },
                true,
            ),
        )
        .await
        .unwrap();
    assert_eq!(ids(&legacy), got);
    assert!(legacy["items"]
        .to_string()
        .contains("Synthetic durable fact"));

    // Abstained, or only ids that were never offered: no task memory.
    let none = with(json!({"use":[]}), &retrieval, &f, "abstain").await;
    assert_eq!(ids(&none), Vec::<String>::new());
    let invented = with(
        finish(&["mem_invented".to_owned()]),
        &retrieval,
        &f,
        "invented",
    )
    .await;
    assert_eq!(ids(&invented), Vec::<String>::new());

    // No usable answer (a failed call, or a request for more): the floor's result.
    for (phase, answer) in [
        ("failed", Value::Null),
        ("invalid", json!({"action":"search","query":"x"})),
    ] {
        let fallback = with(answer, &retrieval, &f, phase).await;
        assert_eq!(ids(&fallback), best, "{phase}");
    }

    // A reranker outage: the model is never asked; EX-203's similarity
    // fallback delivers at most two memories, marked as such.
    f.fake.behavior.store(2, Ordering::SeqCst);
    let outage = with(finish(&all), &retrieval, &f, "outage").await;
    let shown = outage["items"].as_array().unwrap();
    assert!(
        shown.len() <= crate::memory::retrieval::automatic::FALLBACK_ITEMS,
        "{shown:?}"
    );
    assert!(shown
        .iter()
        .all(|i| i["admission"] == crate::memory::retrieval::automatic::FALLBACK_RULE));

    // An asked lookup is never chosen for.
    f.fake.behavior.store(0, Ordering::SeqCst);
    let asked = TEST_ANSWER
        .scope(json!({"use":[]}), async {
            retrieval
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
                .unwrap()
        })
        .await;
    assert!(!ids(&asked).is_empty());
}
