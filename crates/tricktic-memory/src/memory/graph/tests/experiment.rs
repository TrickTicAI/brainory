//! Inactive EX-93 experiment. No serving route or provider activation.
use super::*;
use crate::memory::retrieval::Retrieval;
use memory_protocol::memory::retrieval::{Budget, Recall};
use sha2::{Digest, Sha256};
use std::time::Instant;

// Intentionally reuses authorized Graph::page. One search and one bounded page;
// no cursor chase, guessed entity, co-occurrence expansion or copied cache.
async fn expand(f: &Fixture, name: &str) -> BTreeSet<String> {
    let found = f
        .page(
            Query {
                search: Some(name.into()),
                limit: Some(2),
                ..Default::default()
            },
            "entities",
        )
        .await;
    let entities = found["entities"].as_array().unwrap();
    if found["partial"] == true || entities.len() != 1 || entities[0]["canonical_name"] != name {
        return BTreeSet::new();
    }
    let page = f
        .page(
            Query {
                focus_entity_id: Some(entities[0]["id"].as_str().unwrap().parse().unwrap()),
                relation_kind: Some("depends_on".into()),
                max_depth: Some(2),
                node_limit: Some(8),
                edge_limit: Some(12),
                limit: Some(12),
                ..Default::default()
            },
            "neighborhood",
        )
        .await;
    assert!(page["entities"].as_array().unwrap().len() < 8);
    assert!(page["edges"].as_array().unwrap().len() <= 12);
    page["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["confidence"] == "confirmed")
        .filter_map(|e| e["evidence_memory_item_id"].as_str().map(str::to_owned))
        .take(8)
        .collect()
}

async fn relation(f: &Fixture, left: &str, right: &str, id: &str, summary: &str) -> SourceRef {
    let mut record = f.record.clone();
    record.id = id.into();
    record.lineage_id = Uuid::new_v4();
    record.title = format!("{left} dependency");
    record.summary = summary.into();
    record.content = format!("{left} depends on {right}. {summary}");
    record.confidence = "confirmed".into();
    let source = f.add(record.clone()).await;
    let mut r = f.reference.clone();
    r.sources = vec![source.clone()];
    f.seed(&r, &[left, right]).await;
    f.graph
        .relate(
            &r,
            &Uuid::new_v4().to_string(),
            Relation {
                source_entity_id: f.id(left).await,
                target_entity_id: f.id(right).await,
                relation_kind: "depends_on".into(),
                quote: record.content,
                valid_from: record.valid_from,
                valid_until: None,
            },
        )
        .await
        .unwrap();
    source
}

#[tokio::test]
async fn bounded_graph_comparison_retains_inactive_experiment() {
    if skip() {
        return;
    }
    let started = time::OffsetDateTime::now_utc();
    let f = fixture().await;
    relation(
        &f,
        "Checkout",
        "Orders",
        "mem_exp_orders",
        "Order writes require the ledger migration.",
    )
    .await;
    let ledger = relation(
        &f,
        "Orders",
        "Ledger",
        "mem_exp_ledger",
        "Ledger migration must precede deployment; never use a live database.",
    )
    .await;
    relation(
        &f,
        "Reports",
        "Replica",
        "mem_exp_replica",
        "Read replica credentials are read only.",
    )
    .await;
    let cases = [
        (
            "Which migration gates Checkout dependencies?",
            "Checkout",
            vec!["mem_exp_orders", "mem_exp_ledger"],
        ),
        (
            "What must precede deploying Orders?",
            "Orders",
            vec!["mem_exp_orders", "mem_exp_ledger"],
        ),
        (
            "Which credentials constrain Reports dependencies?",
            "Reports",
            vec!["mem_exp_replica"],
        ),
        ("Explain Missing service dependencies", "Missing", vec![]),
        ("Explain the ambiguous Or dependencies", "Or", vec![]),
    ];
    let retrieval = Retrieval {
        store: f.graph.store.clone(),
        provider: None,
    };
    let mut baseline_hits = 0;
    let mut candidate_hits = 0;
    let mut baseline_count = 0;
    let mut candidate_count = 0;
    let mut relevant = 0;
    let mut latency = vec![];
    let mut semantic_cases = 0;
    for (query, seed, expected) in &cases {
        let baseline = retrieval
            .recall(
                &f.scope,
                &f.fence,
                Recall {
                    query: (*query).into(),
                    budget: Budget {
                        max_items: Some(8),
                        max_tokens: Some(4000),
                        max_chars: Some(16000),
                        relevance_threshold: Some(0.55),
                    },
                    ..Default::default()
                },
                false,
            )
            .await
            .unwrap();
        semantic_cases += usize::from(baseline["semantic_available"] == true);
        let ids: BTreeSet<String> = baseline["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v["id"].as_str().map(str::to_owned))
            .collect();
        let start = Instant::now();
        let added = expand(&f, seed).await;
        latency.push(start.elapsed().as_secs_f64() * 1000.0);
        let candidate: BTreeSet<_> = ids.union(&added).cloned().collect();
        baseline_hits += expected.iter().filter(|id| ids.contains(**id)).count();
        candidate_hits += expected
            .iter()
            .filter(|id| candidate.contains(**id))
            .count();
        relevant += expected.len();
        baseline_count += ids.len();
        candidate_count += candidate.len();
        if expected.is_empty() {
            assert!(added.is_empty());
        }
    }
    // Erasure fences affect the next query/export without rewriting immutable sources.
    f.erase(&ledger).await;
    assert!(!expand(&f, "Checkout").await.contains(&ledger.id));
    use crate::memory::jobs::family::Family;
    let export = f.graph.export_page(&f.scope, &f.fence, None).await.unwrap();
    assert!(!export.to_string().contains(&ledger.id));
    latency.sort_by(f64::total_cmp);
    let p95 = latency[latency.len() - 1]; // nearest-rank p95 for five cases
    let baseline_precision = if baseline_count == 0 {
        None
    } else {
        Some(baseline_hits as f64 / baseline_count as f64)
    };
    let candidate_precision = if candidate_count == 0 {
        None
    } else {
        Some(candidate_hits as f64 / candidate_count as f64)
    };
    let gain = (candidate_hits as f64 - baseline_hits as f64) / relevant as f64;
    let precision_ok = baseline_precision
        .zip(candidate_precision)
        .is_some_and(|(a, b)| b >= a);
    let semantic_ready = semantic_cases == cases.len();
    assert!(
        !semantic_ready,
        "no live or paid provider is configured in this fixture"
    );
    let case_digest = hex::encode(Sha256::digest(serde_json::to_vec(&cases).unwrap()));
    let report = json!({
        "format_version":"personal-memory-component/v1", "run_id":Uuid::new_v4(),
        "component":"context_graph", "baseline":{"release":"18d8cc3b","configuration":"current hybrid entry point; provider=None; threshold=0.55; max_items=8"},
        "candidate":{"release":"EX-93","configuration":"baseline plus exact seed; depends_on; depth=2; nodes=8; edges=12; added evidence<=8; test-only"},
        "corpus_case_set_digest":case_digest,"model_versions":{"embedding":null,"reranker":null},
        "prompt_version":null,"rubric_version":"mem93-evidence-ids/v1",
        "time_window":{"start":started.to_string(),"end":time::OffsetDateTime::now_utc().to_string()},
        "metrics":[
            {"name":"baseline.evidence_recall","value":baseline_hits as f64/relevant as f64,"unit":"fraction","denominator":relevant},
            {"name":"candidate.evidence_recall","value":candidate_hits as f64/relevant as f64,"unit":"fraction","denominator":relevant},
            {"name":"baseline.precision","value":baseline_precision,"unit":"fraction","denominator":baseline_count},
            {"name":"candidate.precision","value":candidate_precision,"unit":"fraction","denominator":candidate_count},
            {"name":"added_latency_p95","value":p95,"unit":"ms","denominator":cases.len()},
            {"name":"semantic_baseline_available","value":semantic_cases,"unit":"cases","denominator":cases.len()}
        ],
        "exclusions":["private/live corpus","live providers"],"uncertainty":"five deterministic synthetic cases; no population inference",
        "limitations":["semantic baseline unavailable; current hybrid entry point runs lexical fallback","fixture latency is not production latency","not an answer-quality judge"],
        "gates":{"semantic_baseline":semantic_ready,"recall_gain_at_least_10pp":gain>=0.1,"no_precision_regression":precision_ok,"added_p95_at_most_100ms":p95<=100.0},
        "promotion":"inactive","reason":"required semantic baseline unavailable; synthetic result alone cannot authorize serving"
    });
    println!("MEM93_GRAPH_REPORT={report}");
}

#[tokio::test]
async fn graph_experiment_abstains_on_ambiguity_stale_edges_and_scope_changes() {
    if skip() {
        return;
    }
    let f = fixture().await;
    let source = relation(&f, "API", "Store", "mem_exp_api", "Use the admitted store.").await;
    assert!(expand(&f, "API").await.contains(&source.id));
    // Substring matches never guess an entity, and duplicate vocabulary is ambiguous.
    f.seed(&f.reference, &["API shadow"]).await;
    assert!(expand(&f, "API").await.is_empty());
    assert!(expand(&f, "AP").await.is_empty());
    sqlx::query("UPDATE memory_graph_relations SET valid_until=now()-interval '1 second' WHERE relation_kind='depends_on'")
        .execute(&f.pool).await.unwrap();
    assert!(expand(&f, "Store").await.is_empty());
    // Co-occurrence exists after seed, but is not evidence of a dependency.
    f.seed(&f.reference, &["Unrelated", "Other"]).await;
    assert!(expand(&f, "Unrelated").await.is_empty());
    let foreign = fixture().await;
    assert!(expand(&foreign, "Store").await.is_empty());
    let ledger = f.erase(&source).await;
    assert!(expand(&f, "Store").await.is_empty());
    use crate::memory::jobs::family::Family;
    assert!(f
        .graph
        .erase_batch(&f.scope, &f.fence, ledger)
        .await
        .unwrap());
    assert!(f
        .graph
        .verify_absent(&f.scope, &f.fence, ledger)
        .await
        .unwrap());
}

#[tokio::test]
async fn graph_experiment_stops_at_fanout_without_cursor_expansion() {
    if skip() {
        return;
    }
    let f = fixture().await;
    for n in 0..15 {
        relation(
            &f,
            "Hub",
            &format!("Leaf {n}"),
            &format!("mem_fanout_{n}"),
            "Synthetic bounded dependency.",
        )
        .await;
    }
    let evidence = expand(&f, "Hub").await;
    assert!(!evidence.is_empty());
    assert!(evidence.len() <= 7, "eight-node cap includes the root");
}
