//! Actual scoped SQL/selection/delivery, using only frozen invented MEM128 inputs.
use super::*;

const CASES: &str =
    include_str!("../../../../../../scripts/dev/memory-evaluation/mem128-cases.json");
const LABELS: &str =
    include_str!("../../../../../../scripts/dev/memory-evaluation/mem128-labels.json");
const JEV: &str =
    include_str!("../../../../../../scripts/dev/memory-evaluation/mem128-jev-results.jsonl");

#[tokio::test]
async fn mem128_actual_retrieval_stage_comparison() {
    // Compare selection and delivery, not the host's PostgreSQL scheduling.
    // Keep external I/O from consuming the production recall deadline.
    let _clock = timing::test_clock::pause().await;
    let cases: Value = serde_json::from_str(CASES).unwrap();
    let labels: Value = serde_json::from_str(LABELS).unwrap();
    let decisions: Vec<Value> = JEV
        .lines()
        .skip(1)
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    let mut results = vec![];
    for case in cases["cases"].as_array().unwrap() {
        let f = empty_fixture().await;
        let mut records = vec![];
        for memory in case["candidates"].as_array().unwrap() {
            let mut r = f.record.clone();
            r.id = memory["id"].as_str().unwrap().into();
            r.lineage_id = Uuid::new_v4();
            r.aliases.clear();
            r.title = "Recorded decision".into();
            r.summary = memory["text"].as_str().unwrap().into();
            r.content = r.summary.clone();
            records.push(version(r));
        }
        import(&f, records).await.unwrap();
        let other = empty_fixture().await;
        let mut alien = other.record.clone();
        alien.id = "mem_foreign_scope".into();
        alien.title = case["task"].as_str().unwrap().into();
        alien.summary = case["candidates"][0]["text"].as_str().unwrap().into();
        import(&other, vec![version(alien)]).await.unwrap();
        let mut q = query();
        q.query = case["task"].as_str().unwrap().into();
        let mut access = f
            .retrieval
            .selection_gate(&f.scope, &f.fence)
            .await
            .unwrap();
        let candidates = f.retrieval.candidates(&mut access, &q, None).await.unwrap();
        access.tx.rollback().await.unwrap();
        let candidate_ids: Vec<_> = candidates.iter().map(|(r, _)| r.id.clone()).collect();
        assert!(!candidate_ids.iter().any(|id| id == "mem_foreign_scope"));
        // Text supplied to the original decision call must still be exact. The
        // counterfactual uses its frozen full three-record context, not new scores.
        for (record, _) in &candidates {
            let original = case["candidates"]
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["id"] == record.id)
                .unwrap();
            assert_eq!(record.summary, original["text"].as_str().unwrap());
        }
        let deliberate = f
            .retrieval
            .recall(&f.scope, &f.fence, q.clone(), false)
            .await
            .unwrap();
        let automatic = f
            .retrieval
            .recall(&f.scope, &f.fence, q, true)
            .await
            .unwrap();
        let decision = decisions.iter().find(|r| r["case"] == case["id"]).unwrap();
        let selected = decision["selected"].as_array().unwrap();
        let intersection = |ids: &Value| -> Vec<Value> {
            selected
                .iter()
                .filter(|id| ids.as_array().unwrap().contains(id))
                .cloned()
                .collect()
        };
        let raw_ids = json!(candidate_ids);
        let hypothetical = intersection(&raw_ids);
        let after_deliberate = intersection(&deliberate["memory_item_ids"]);
        let after_automatic = intersection(&automatic["memory_item_ids"]);
        for response in [&deliberate, &automatic] {
            assert!(!response["memory_item_ids"]
                .as_array()
                .unwrap()
                .contains(&json!("mem_foreign_scope")));
        }
        for item in automatic["items"].as_array().unwrap() {
            // EX-203: the receipt travels beside the item; the line ends
            // with the memory's short handle.
            assert!(item["recall_id"].is_string());
            assert!(item["injection_text"].as_str().unwrap().ends_with(&format!(
                "({})",
                crate::memory::retrieval::shape::text::handle(item["id"].as_str().unwrap())
            )));
        }
        results.push(
            json!({"case":case["id"],"expected":labels[case["id"].as_str().unwrap()],
            "authorized_candidates":raw_ids,"deliberate":deliberate["memory_item_ids"],
            "automatic":automatic["memory_item_ids"],"automatic_omissions":automatic["omissions"],
            "jev_original_context":selected,"jev_intersect_candidates":hypothetical,
            "jev_intersect_deliberate":after_deliberate,"jev_intersect_automatic":after_automatic,
            "automatic_response":automatic}),
        );
    }
    assert_eq!(results.len(), 12);
    if let Ok(path) = std::env::var("MEM128_ACTUAL_REPORT") {
        std::fs::write(path, serde_json::to_vec_pretty(&results).unwrap()).unwrap();
    }
}
