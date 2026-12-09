use super::*;
use adapters::Adapter;
#[tokio::test]
async fn codex_offers_bounded_recall_by_owner_decision() {
    // A connected Writer is not proof of this optional mode. No database,
    // executable, credential or provider request is needed to inspect offers.
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://unused:unused@localhost/unused")
        .unwrap();
    let adapter = CodexSubscription::new(
        "/unused/codex".into(),
        "/unused/scratch".into(),
        pool,
        std::sync::Arc::new(Custody::fixture()),
    )
    .unwrap();
    let model = codex::CodexSubscription::selection("synthetic-model");
    assert!(adapter.offers(&model));
    let modes = adapter.generation_modes(&model);
    assert!(modes.contains(&Mode::Distill));
    assert!(modes.contains(&Mode::Entities));
    // EX-158 owner decision: Codex may serve the researcher. The CLI has no
    // output-token control; the event byte cap and schema limits bound it.
    assert!(modes.contains(&Mode::BoundedRecall));
}

#[test]
fn explicit_schemas_reject_bad_scores_ids_extra_fields_secrets_and_payloads() {
    for mode in Mode::ALL {
        let input = synthetic(mode);
        let output = fake_output(&input);
        response(&input, &json!({"output":output})).unwrap();
        assert!(response(&input, &json!({"output":null})).is_err());
    }
    for (verdict, score) in [
        ("positive", -0.1),
        ("negative", 0.1),
        ("mixed", 0.6),
        ("unknown", 0.01),
    ] {
        assert!(response(
            &synthetic(Mode::Usefulness),
            &json!({"output":{"verdict":verdict,"score":score,"reason":"x"}})
        )
        .is_err());
    }
    for mode in [
        Mode::Quality,
        Mode::ReflectionQuality,
        Mode::Correction,
        Mode::PromotionAudit,
    ] {
        let input = synthetic(mode);
        let mut output = fake_output(&input);
        output["results"][0]["id"] = json!("unknown");
        assert!(response(&input, &json!({"output":output})).is_err());
    }
    let input = synthetic(Mode::Distill);
    let fact = json!({"title":"x","content":"password=synthetic","summary":"x","tags":[],"kind":"semantic"});
    assert!(response(&input, &json!({"output":{"facts":[fact]}})).is_err());
    assert!(response(&synthetic(Mode::Entities), &json!({"output":{"items":[{"id":"setup","entities":[{"name":"","kind":null,"aliases":[]}]}]}})).is_err());
    let mut invalid = input.clone();
    invalid["schema_revision"] = json!("wrong");
    assert!(request(&invalid).is_err());
    // EX-202: the Writer and Judge read a conversation part, so their input
    // may exceed the general limit up to the session limit, and no further.
    invalid = input.clone();
    invalid["evidence"]["content"] = json!("x".repeat(MAX_INPUT_BYTES));
    request(&invalid).unwrap();
    invalid["evidence"]["content"] = json!("x".repeat(MAX_SESSION_INPUT_BYTES));
    assert!(request(&invalid).is_err());
    let mut other = synthetic(Mode::Usefulness);
    other["evidence"]["content"] = json!("x".repeat(MAX_INPUT_BYTES));
    assert!(request(&other).is_err());
    let digest = "0123456789abcdef".repeat(4);
    let mut evidence = input.clone();
    evidence["evidence"]["document_ingest"] = json!({"source_sha256":digest,"excerpt_sha256":digest,"document_fingerprint":format!("sha256:{digest}")});
    request(&evidence).unwrap();
    evidence["evidence"]["unscoped_hash"] = json!(digest);
    assert!(request(&evidence).is_err());
    assert!(batches(
        Mode::PromotionAudit,
        json!({"candidates":[{"id":"same"},{"id":"same"}]})
    )
    .is_err());
}
#[test]
fn exact_model_parameters_and_retention_routing_are_bounded_without_a_price() {
    let c = fixture::contract();
    let adapter = OpenRouter::new(c.clone()).unwrap();
    let mut m = Model {
        provider: "openrouter-generation".into(),
        model: c.model.clone(),
        model_revision: c.revision.clone(),
        catalog_revision: c.catalog_revision.clone(),
        parameters: Default::default(),
        capability: Capability::StructuredGeneration,
        placement: Placement::Cloud,
        endpoint: http::ENDPOINT.into(),
        region: "global".into(),
        credential: None,
        space: None,
    };
    let input = synthetic(Mode::Distill);
    // No rate card exists: the exact model and a bounded request are enough.
    assert!(adapter.sends(&m, &input));
    assert_eq!(adapter.estimate(&m, &input), None);
    m.parameters.insert("max_tokens".into(), json!(8193));
    assert!(!adapter.sends(&m, &input));
    m.parameters.clear();
    m.parameters.insert("temperature".into(), json!(5));
    assert!(!adapter.sends(&m, &input));
    m.parameters.clear();
    let mut zdr = c;
    zdr.retention = Retention::ZeroRetentionRoutingRequired;
    let body = wire::payload(&zdr, &m, &input).unwrap();
    assert_eq!(body["provider"]["zdr"], true);
    // A heavily escaped session fits even when the transport encodes it again.
    let mut conflict = synthetic(Mode::Correction);
    conflict["evidence"]["conflict_check_sources"] = json!([{"excerpt":"\"".repeat(60_000)}]);
    assert_eq!(input_limit(&conflict), MAX_SESSION_INPUT_BYTES);
    wire::payload(&zdr, &m, &conflict).unwrap();
    let sources = conflict["evidence"]
        .as_object_mut()
        .unwrap()
        .remove("conflict_check_sources")
        .unwrap();
    conflict["evidence"]["candidates"][0]["sources"] = sources;
    assert_eq!(input_limit(&conflict), 32_768);
    assert!(request(&conflict).is_err());
    m.model = "other/model".into();
    assert!(!adapter.sends(&m, &input));
}
