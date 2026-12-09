//! Captured subscription outputs, unchanged, through the disposable worker.
//! Portable to the frozen baseline; no network or production credentials.
use super::*;

#[tokio::test]
async fn formation_model_capture_replay() {
    let Ok(input) = std::env::var("MEM118_MODEL_CAPTURE") else {
        return;
    };
    assert!(!skip(), "replay requires a disposable database");
    let capture: Value = serde_json::from_str(&std::fs::read_to_string(input).unwrap()).unwrap();
    let arm = std::env::var("MEM118_MODEL_ARM").unwrap();
    let mut observations = vec![];
    for case in capture["cases"].as_array().unwrap() {
        let mut f = Fixture::new().await;
        let mut sources = vec![];
        for source in case["sources"].as_array().unwrap() {
            let mut record = f.record.clone();
            record.content = source["text"].as_str().unwrap().into();
            sources.push(
                f.add_named(record, source["id"].as_str().unwrap().into())
                    .await,
            );
        }
        if sources.is_empty() {
            observations.push(json!({"id":case["id"],"status":"no_admitted_sources","current":0}));
            continue;
        }
        f.reference.sources = sources;
        let output = &case["arms"][&arm];
        *f.fake.facts.lock().unwrap() = output["writer"].clone();
        // Missing/unparseable votes stay invalid. No invented score, truncation
        // of reasons, or removal of unexpected model fields.
        *f.fake.quality.lock().unwrap() = output["quality"]
            .as_object()
            .map(|_| output["quality"].clone())
            .unwrap_or_else(|| json!({"score":null,"reason":null}));
        let target = if let Some(text) = case["target"].as_str() {
            let mut record = f.record.clone();
            record.kind = "semantic".into();
            record.content = text.into();
            Some(f.add(record).await)
        } else {
            None
        };
        let job = f
            .submit(Options {
                supersedes: target.as_ref().map(|t| Target {
                    id: t.id.clone(),
                    revision: 1,
                }),
                ..Options::default()
            })
            .await;
        f.drain().await;
        let state = f.state(job).await;
        if output["correction"].is_object() {
            *f.fake.quality.lock().unwrap() = output["correction"].clone();
        }
        f.worker.dispatch_learning().await.unwrap();
        f.drain().await;
        let current: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_item_versions WHERE is_latest AND status='active' AND payload#>>'{metadata,source}'='memory_consolidation'").fetch_one(&f.pool).await.unwrap();
        let records: Vec<Value> = sqlx::query_scalar("SELECT payload FROM memory_item_versions WHERE is_latest AND status='active' AND payload#>>'{metadata,source}'='memory_consolidation' ORDER BY id").fetch_all(&f.pool).await.unwrap();
        let evidence: i64 = sqlx::query_scalar("SELECT count(DISTINCT s.incarnation_id) FROM memory_item_sources s JOIN memory_item_versions v ON v.id=s.item_id WHERE v.is_latest AND v.payload#>>'{metadata,source}'='memory_consolidation'").fetch_one(&f.pool).await.unwrap();
        let correction = if let Some(target) = target {
            let old = f
                .store
                .detail(&f.scope, &f.fence, &target.id)
                .await
                .unwrap();
            assert_eq!(old.record.content, case["target"].as_str().unwrap());
            json!({"history_preserved":true,"successor":old.successor_id.is_some()})
        } else {
            Value::Null
        };
        observations.push(json!({"id":case["id"],"status":state.0,"reason":state.1,"current":current,"records":records,"sources":evidence,"correction":correction}));
    }
    std::fs::write(
        std::env::var("MEM118_MODEL_OUTPUT").unwrap(),
        serde_json::to_string_pretty(&json!({"arm":arm,"observations":observations})).unwrap(),
    )
    .unwrap();
}
