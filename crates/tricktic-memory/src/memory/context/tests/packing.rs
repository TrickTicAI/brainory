//! Frozen actual-path packing experiment; no provider scores or live data.
use super::*;
use memory_protocol::memory::retrieval::{Budget, Recall};
use std::io::Write;
use std::process::{Command, Stdio};

const CASES: &str =
    include_str!("../../../../../../scripts/dev/memory-evaluation/mem124-packing-v1.json");
const INDEPENDENT: &str =
    include_str!("../../../../../../scripts/dev/memory-evaluation/mem124-independent-v1.json");
const FINAL: &str =
    include_str!("../../../../../../scripts/dev/memory-evaluation/mem124-independent-v2.json");

fn render(pack: &TaskContextPack) -> Value {
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../scripts/dev/memory-evaluation/mem124_render.py"
    );
    let mut child = Command::new("python3")
        .args(["-I", script])
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(pack).unwrap())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    serde_json::from_slice(&output.stdout).unwrap()
}

#[tokio::test]
async fn mem124_actual_retrieval_to_rendered_context_preserves_fitting_evidence() {
    let mut fixture: Value = serde_json::from_str(CASES).unwrap();
    for independent in [INDEPENDENT, FINAL] {
        let independent: Value = serde_json::from_str(independent).unwrap();
        assert_eq!(fixture["archive"], independent["archive"]);
        fixture["cases"]
            .as_array_mut()
            .unwrap()
            .extend(independent["cases"].as_array().unwrap().iter().cloned());
    }
    let mut results = vec![];
    for case in fixture["cases"].as_array().unwrap() {
        if std::env::var("MEM124_SPLIT").is_ok_and(|split| case["split"] != split) {
            continue;
        }
        let f = fixture::fixture().await;
        let query = case["query"].as_str().unwrap();
        let mut records = vec![];
        for fact in case["facts"].as_array().unwrap() {
            let mut record = f.record.clone();
            record.id = fact[0].as_str().unwrap().into();
            record.lineage_id = Uuid::new_v4();
            record.aliases.clear();
            record.title = fact[1].as_str().unwrap().into();
            record.summary = fact[2].as_str().unwrap().into();
            record.content = record.summary.clone();
            records.push(record);
        }
        if case["oversized_archive"] == true {
            let mut archive = f.record.clone();
            archive.id = fixture["archive"]["id"].as_str().unwrap().into();
            archive.aliases.clear();
            archive.title = query.into();
            archive.summary = fixture["archive"]["line"]
                .as_str()
                .unwrap()
                .repeat(fixture["archive"]["repeat"].as_u64().unwrap() as usize);
            archive.content = archive.summary.clone();
            records.push(archive);
        }
        f.import(records.clone()).await;
        // An identical foreign fact cannot enter via a display name or query.
        let foreign = fixture::fixture().await;
        let mut alien = foreign.record.clone();
        alien.id = "mem_foreign".into();
        alien.title = query.into();
        alien.summary = "Unrelated repository claims immediate publication.".into();
        foreign.import(vec![alien]).await;
        let recall = f
            .context
            .retrieval
            .recall(
                &f.scope,
                &f.fence,
                Recall {
                    query: query.into(),
                    budget: Budget {
                        max_items: Some(30),
                        max_chars: Some(20000),
                        max_tokens: Some(6000),
                        relevance_threshold: Some(0.55),
                    },
                    ..Default::default()
                },
                false,
            )
            .await
            .unwrap();
        let mut request = f.request();
        request.subject = TaskContextSubject::FreeText {
            text: query.into(),
            path_hints: vec![],
        };
        request.max_tokens = case["max_tokens"].as_u64().unwrap() as u32;
        let pack = f
            .context
            .compose(&f.scope, &f.fence, "mem124-first-task", request)
            .await
            .unwrap();
        let section = &pack.sections.experiential_gotchas;
        let ids = section
            .entries
            .iter()
            .map(|r| &r.memory_item_id)
            .collect::<Vec<_>>();
        let rendered = render(&pack);
        let output = rendered["text"].as_str().unwrap();
        let rendered_entries = output
            .lines()
            .filter_map(|line| line.strip_prefix("- experiential_gotchas "))
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        let complete = case["expected"].as_array().unwrap().iter().all(|id| {
            let id = id.as_str().unwrap();
            let original = records.iter().find(|r| r.id == id).unwrap();
            section.entries.iter().any(|r| {
                r.memory_item_id == id
                    && r.summary == original.summary
                    && r.source_authority == original.source_authority
                    && r.trust_tier == original.trust_tier
                    && r.review_status == original.review_status
                    && r.provenance.iter().any(|p| p.source_ref == id)
            }) && rendered_entries
                .iter()
                .any(|r| r["memory_item_id"] == id && r["summary"] == original.summary)
        });
        assert!(!output.contains("mem_foreign"));
        assert!(pack.budget.used_tokens <= pack.budget.max_tokens);
        assert!(section.budget.used_tokens <= section.budget.allocated_tokens);
        assert!(output.len() <= 6000);
        let retrieval_complete = case["expected"]
            .as_array()
            .unwrap()
            .iter()
            .all(|id| recall["memory_item_ids"].as_array().unwrap().contains(id));
        results.push(json!({"case":case["id"],"split":case["split"],
            "retrieved_ids":recall["memory_item_ids"],"packed_ids":ids,
            "rendered_ids":rendered_entries.iter().map(|r| &r["memory_item_id"]).collect::<Vec<_>>(),
            "expected_ids":case["expected"],"complete_evidence":complete,
            "retrieval_complete":retrieval_complete,
            "omitted_entries":section.budget.omitted_entries,
            "allocated_tokens":section.budget.allocated_tokens,"used_tokens":section.budget.used_tokens,
            "rendered":rendered}));
    }
    assert!(!results.is_empty());
    if let Ok(path) = std::env::var("MEM124_REPORT") {
        std::fs::write(path, serde_json::to_vec_pretty(&results).unwrap()).unwrap();
    }
    for result in results {
        assert_eq!(
            result["retrieval_complete"], true,
            "upstream loss: {}",
            result["case"]
        );
        // Coverage labels do not prescribe order for equally relevant facts.
        let sorted = |key: &str| {
            let mut ids = result[key]
                .as_array()
                .unwrap()
                .iter()
                .map(|id| id.as_str().unwrap())
                .collect::<Vec<_>>();
            ids.sort_unstable();
            ids
        };
        assert_eq!(
            sorted("packed_ids"),
            sorted("expected_ids"),
            "{}",
            result["case"]
        );
        assert_eq!(result["complete_evidence"], true, "{}", result["case"]);
    }
}
