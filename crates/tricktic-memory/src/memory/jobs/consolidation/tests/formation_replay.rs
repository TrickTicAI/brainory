//! Portable test instrumentation for the frozen main/candidate comparison.
//! The comparison runner copies this unchanged into a disposable baseline tree.
use super::*;
#[tokio::test]
async fn formation_frozen_replay() {
    let Ok(output) = std::env::var("MEM118_FORMATION_OUTPUT") else {
        return;
    };
    assert!(!skip(), "comparison requires a disposable database");
    let data: Value = serde_json::from_str(
        &std::fs::read_to_string(std::env::var("MEM118_FORMATION_CASES").unwrap()).unwrap(),
    )
    .unwrap();
    let structured = std::env::var("MEM118_FORMATION_VARIANT").unwrap() == "candidate";
    let mut observations = vec![];
    for case in data["cases"].as_array().unwrap() {
        let mut f = Fixture::new().await;
        *f.fake.quality.lock().unwrap() = json!({"score":0.95,"reason":"Frozen fixture vote","relationship":if structured {"equivalent"} else {"refines"}});
        let mut succeeded = 0;
        for variant in case["variants"].as_array().unwrap() {
            let text = variant.as_str().unwrap();
            let mut record = f.record.clone();
            record.content = text.into();
            let source = f.add(record).await;
            f.reference.sources = vec![source.clone()];
            let mut fact = fact_with(case["subject"].as_str().unwrap(), text);
            if structured {
                fact["knowledge"] = json!({"version":"memory.formation.v1","category":case["category"],"state":case["state"],
                    "subject":case["subject"],"claim":case["claim"],"reasons":case["reasons"],"alternatives":[],
                    "conditions":case["conditions"],"exceptions":case["exceptions"],"steps":[],
                    "evidence":[{"source_id":source.id,"quote":text}]});
            }
            *f.fake.facts.lock().unwrap() = json!({"facts":[fact]});
            let job = f.submit(Options::default()).await;
            f.drain().await;
            f.worker.dispatch_learning().await.unwrap();
            f.drain().await;
            succeeded += i64::from(f.state(job).await.0 == "succeeded");
        }
        let current: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_item_versions WHERE is_latest AND status='active' AND payload#>>'{metadata,source}'='memory_consolidation'").fetch_one(&f.pool).await.unwrap();
        let sources: i64 = sqlx::query_scalar("SELECT count(DISTINCT s.incarnation_id) FROM memory_item_sources s JOIN memory_item_versions v ON v.id=s.item_id WHERE v.is_latest AND v.payload#>>'{metadata,source}'='memory_consolidation'").fetch_one(&f.pool).await.unwrap();
        let versions: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_item_versions WHERE payload#>>'{metadata,source}'='memory_consolidation'").fetch_one(&f.pool).await.unwrap();
        observations.push(json!({"id":case["id"],"inputs":case["variants"].as_array().unwrap().len(),"succeeded":succeeded,"current":current,"sources":sources,"versions":versions}));
    }
    std::fs::write(output, serde_json::to_string_pretty(&json!({"format":"memory.formation.observations/v1","variant":if structured {"candidate"} else {"baseline"},"observations":observations})).unwrap()).unwrap();
}
