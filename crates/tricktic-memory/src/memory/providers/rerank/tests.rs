use super::*;
use adapters::Adapter;
mod bursts;
mod chooser;
mod database;
mod deliberate;
mod fixture;
mod lifecycle;
mod lite;
mod model_replay;
mod reliability;
mod task_start;
mod transport;

#[test]
fn release_reference_requires_exact_score_contract_and_preserves_owner_calibration() {
    let mut m = model();
    m.provider = OPENROUTER_PROVIDER.into();
    m.model = OPENROUTER_MODEL.into();
    m.model_revision = OPENROUTER_REVISION.into();
    let point = |m: &Model, stored| rank::operating_point(Surface::Rerank, m, stored);
    assert_eq!(point(&m, None).value, Some(0.75));
    assert_eq!(point(&m, None).source, "release_reference_mem98_runtime_v1");
    for value in [0.0, 0.45, 0.95, 1.0] {
        let selected = point(&m, Some(json!(value)));
        assert_eq!(selected.value, Some(value));
        assert_eq!(selected.source, "stored_calibration");
    }
    for value in [Value::Null, json!("invalid"), json!(-1.0), json!(2.0)] {
        let selected = point(&m, Some(value));
        assert_eq!(selected.value, None);
        assert_eq!(selected.source, "stored_calibration");
    }
    assert_eq!(
        rank::operating_point(Surface::LearnedRerank, &m, None).value,
        None
    );
    for field in [
        "provider",
        "model",
        "revision",
        "catalog",
        "capability",
        "parameters",
    ] {
        let mut changed = m.clone();
        match field {
            "provider" => changed.provider.push_str("-other"),
            "model" => changed.model.push_str("-other"),
            "revision" => changed.model_revision.push_str("-other"),
            "catalog" => changed.catalog_revision.push_str("-other"),
            "capability" => changed.capability = Capability::Embedding,
            "parameters" => {
                changed.parameters.insert("changed".into(), json!(true));
            }
            _ => unreachable!(),
        }
        assert_eq!(point(&changed, None).value, None, "{field}");
    }
}
#[test]
fn openrouter_voyage_rerank_uses_results_and_exact_model() {
    let mut m = model();
    m.provider = OPENROUTER_PROVIDER.into();
    m.model = OPENROUTER_MODEL.into();
    m.model_revision = OPENROUTER_REVISION.into();
    m.endpoint = OPENROUTER_ENDPOINT.into();
    let input = input();
    let payload = wire::payload(&m, &input).unwrap();
    assert_eq!(payload["top_n"], 2);
    assert_eq!(payload["provider"]["only"], json!(["voyageai"]));
    assert_eq!(payload["provider"]["allow_fallbacks"], false);
    let rate = RateCard {
        model_revision: OPENROUTER_REVISION.into(),
        microusd_per_million_tokens: 50_000,
        expires_at: time::OffsetDateTime::now_utc() + time::Duration::hours(1),
    };
    assert!(RerankAdapter::openrouter_voyage(Some(rate.clone())).sends(&m, &input));
    assert!(!RerankAdapter::voyage(Some(rate.clone())).sends(&m, &input));
    // No price is known and none ships with the release: the model still
    // sends, and there is no cost to estimate.
    let unpriced = RerankAdapter::openrouter_voyage(None);
    assert!(unpriced.sends(&m, &input));
    assert_eq!(unpriced.estimate(&m, &input), None);
    let body = json!({"model":OPENROUTER_MODEL,"results":[{"index":1,"relevance_score":0.1},{"index":0,"relevance_score":0.9}],"usage":{"total_tokens":10}});
    let reply = wire::decode(&m, &input, &serde_json::to_vec(&body).unwrap(), Some(&rate)).unwrap();
    assert_eq!(reply.value["scores"][0]["id"], "b");
    assert_eq!(reply.cost, Cost::Estimated { microusd: 1 });
    // Without a card, a reply that reports no cost has an unknown cost.
    let reply = wire::decode(&m, &input, &serde_json::to_vec(&body).unwrap(), None).unwrap();
    assert_eq!(reply.cost, Cost::Unknown);
    // The cost OpenRouter reports with the reply is what is recorded, card or not.
    let mut billed = body.clone();
    billed["usage"]["cost"] = json!(0.0000005);
    for card in [None, Some(&rate)] {
        let reply = wire::decode(&m, &input, &serde_json::to_vec(&billed).unwrap(), card).unwrap();
        assert_eq!(reply.cost, Cost::Observed { microusd: 1 });
    }
    for cost in [json!(-0.1), json!(1e300)] {
        let mut bad = body.clone();
        bad["usage"]["cost"] = cost;
        assert!(wire::decode(&m, &input, &serde_json::to_vec(&bad).unwrap(), None).is_err());
    }
    let mut upstream = body.clone();
    upstream["model"] = json!("rerank-3");
    assert_eq!(
        wire::decode(
            &m,
            &input,
            &serde_json::to_vec(&upstream).unwrap(),
            Some(&rate)
        )
        .unwrap()
        .observed_model,
        OPENROUTER_MODEL
    );
    for (key, value) in [
        ("model", json!(VOYAGE_MODEL)),
        ("model", json!("other/rerank-3")),
        ("model", json!("rerank-3-extra")),
        ("results", json!([])),
        (
            "results",
            json!([{"index":0,"relevance_score":0.5},{"index":0,"relevance_score":0.5}]),
        ),
        ("usage", json!({"total_tokens":9999999})),
    ] {
        let mut bad = body.clone();
        bad[key] = value;
        assert!(wire::decode(&m, &input, &serde_json::to_vec(&bad).unwrap(), Some(&rate)).is_err());
    }
}
#[test]
fn offline_workflow_conformance_runs_without_training_dependencies() {
    let script =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../clients/agent/test_rerank.py");
    let status = std::process::Command::new("python3")
        .arg(script)
        .status()
        .unwrap();
    assert!(status.success());
}
fn model() -> Model {
    Model {
        provider: "voyage-rerank".into(),
        model: VOYAGE_MODEL.into(),
        model_revision: VOYAGE_REVISION.into(),
        catalog_revision: CATALOG.into(),
        capability: Capability::Rerank,
        parameters: Default::default(),
        placement: Placement::Cloud,
        endpoint: ENDPOINT.into(),
        region: REGION.into(),
        credential: None,
        space: None,
    }
}
fn input() -> Value {
    json!({"query":"Synthetic deploy","documents":[{"id":"a","text":"Deploy the service"},{"id":"b","text":"Tea shopping list"}]})
}
#[test]
fn extra_task_candidates_fill_only_the_remaining_request_bytes() {
    // Escaped quotes make the serialized size larger than the preview text.
    let documents: Vec<_> = (0..MAX_CANDIDATES)
        .map(|i| Document {
            id: i.to_string(),
            text: "\"x".repeat(400),
        })
        .collect();
    let mut input = Request {
        query: "task".into(),
        documents: documents.clone(),
    };
    rank::fit_extra_candidates(&mut input).unwrap();
    let kept = input.documents.len();
    assert!(kept > DEFAULT_CANDIDATES && kept < MAX_CANDIDATES);
    assert!(request(&json!(input)).is_ok());
    assert!(input
        .documents
        .iter()
        .zip(&documents)
        .all(|(a, b)| a.id == b.id));
    input.documents.push(documents[kept].clone());
    assert!(request(&json!(input)).is_err());
}

#[test]
fn voyage_wire_payload_limits_indices_scores_and_usage() {
    let m = model();
    let input = input();
    let p = wire::payload(&m, &input).unwrap();
    assert_eq!(p["truncation"], false);
    assert_eq!(p["return_documents"], false);
    let valid = json!({"model":VOYAGE_MODEL,"data":[{"index":1,"relevance_score":0.1},{"index":0,"relevance_score":0.9}],"usage":{"total_tokens":10}});
    let reply = wire::decode(&m, &input, &serde_json::to_vec(&valid).unwrap(), None).unwrap();
    assert_eq!(reply.value["scores"][0]["id"], "b");
    assert_eq!(reply.cost, Cost::Unknown);
    for data in [
        json!([]),
        json!([{"index":0,"relevance_score":0.7},{"index":0,"relevance_score":0.1}]),
        json!([{"index":0,"relevance_score":1.1},{"index":1,"relevance_score":0.0}]),
        json!([{"index":0,"relevance_score":-0.01},{"index":1,"relevance_score":0.0}]),
        json!([{"index":2,"relevance_score":0.5},{"index":1,"relevance_score":0.0}]),
    ] {
        let mut value = valid.clone();
        value["data"] = data;
        assert!(wire::decode(&m, &input, &serde_json::to_vec(&value).unwrap(), None).is_err());
    }
    for (k, v) in [
        ("model", json!("wrong-model")),
        ("usage", json!({"total_tokens":1000000})),
    ] {
        let mut value = valid.clone();
        value[k] = v;
        assert!(wire::decode(&m, &input, &serde_json::to_vec(&value).unwrap(), None).is_err());
    }
    for bad in [
        json!({"query":"x".repeat(4001),"documents":[{"id":"a","text":"x"}]}),
        json!({"query":"x","documents":(0..=MAX_CANDIDATES).map(|i|json!({"id":i.to_string(),"text":"x"})).collect::<Vec<_>>()}),
        json!({"query":"x","documents":[{"id":"a","text":"x".repeat(4001)}]}),
    ] {
        assert!(request(&bad).is_err());
    }
    // No rate card is needed to send.
    assert!(RerankAdapter::voyage(None).sends(&m, &input));
    assert_eq!(RerankAdapter::voyage(None).estimate(&m, &input), None);
}

#[test]
fn rerank_depths_preserve_full_response_identity_and_payload_budget() {
    let m = model();
    for depth in [8, 16, 24] {
        let input = json!({"query":"synthetic cache policy","documents":
            (0..depth).map(|i|json!({"id":format!("d-{i}"),"text":"synthetic cache policy"})).collect::<Vec<_>>()});
        assert_eq!(
            wire::payload(&m, &input).unwrap()["documents"]
                .as_array()
                .unwrap()
                .len(),
            depth
        );
        let mut reply = json!({"model":VOYAGE_MODEL,"data":
            (0..depth).rev().map(|i|json!({"index":i,"relevance_score":0.8})).collect::<Vec<_>>()});
        let decoded = wire::decode(&m, &input, &serde_json::to_vec(&reply).unwrap(), None).unwrap();
        assert_eq!(decoded.value["scores"].as_array().unwrap().len(), depth);
        reply["data"].as_array_mut().unwrap().pop();
        assert!(wire::decode(&m, &input, &serde_json::to_vec(&reply).unwrap(), None).is_err());
    }
    let oversized = json!({"query":"synthetic","documents":
        (0..24).map(|i|json!({"id":format!("d-{i}"),"text":"x".repeat(4000)})).collect::<Vec<_>>()});
    assert!(
        request(&oversized).is_err(),
        "aggregate budget applies below per-document limits"
    );
}
#[test]
fn model_operating_points_come_from_their_own_frozen_observations() {
    let a = evaluation::calibrate(&[
        (true, 0.21, 10),
        (true, 0.23, 20),
        (false, 0.09, 10),
        (false, 0.1, 20),
    ])
    .unwrap();
    let b = evaluation::calibrate(&[
        (true, 0.85, 10),
        (true, 0.83, 20),
        (false, 0.7, 10),
        (false, 0.65, 20),
    ])
    .unwrap();
    assert_eq!(a.threshold, 0.21);
    assert_eq!(b.threshold, 0.83);
    assert_eq!(a.false_injections, 0);
    assert!(evaluation::calibrate(&[(true, 0.5, 1), (false, 0.6, 1)]).is_err());
    assert!(evaluation::calibrate(&[
        (true, f64::NAN, 1),
        (true, 0.5, 1),
        (false, 0.3, 1),
        (false, 0.2, 1)
    ])
    .is_err());
}
