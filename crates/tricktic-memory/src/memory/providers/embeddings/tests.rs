//! Fake transport conformance; no paid requests.
use super::*;
use std::collections::BTreeMap;
mod http;
pub(crate) fn model(provider: &str, dimensions: usize) -> Model {
    let mut model = Model {
        provider: provider.into(),
        model: contract(provider).unwrap().model,
        model_revision: revision(provider).unwrap().into(),
        catalog_revision: CATALOG.into(),
        parameters: BTreeMap::from([("dimensions".into(), json!(dimensions))]),
        capability: Capability::Embedding,
        placement: Placement::Cloud,
        endpoint: if provider != VOYAGE {
            OPENROUTER_ENDPOINT
        } else {
            VOYAGE_ENDPOINT
        }
        .into(),
        region: REGION.into(),
        credential: None,
        space: None,
    };
    model.space = Some(space::identity(&model).unwrap());
    model
}
fn response(model: &Model, count: usize, dimensions: usize) -> Value {
    json!({"object":"list","model":model.model,"data":(0..count).rev().map(|i|json!({"object":"embedding","index":i,"embedding":vec![1.0;dimensions]})).collect::<Vec<_>>(),
        "usage":{"total_tokens":3,"prompt_tokens":3}})
}
#[test]
fn encoding_native_dimensions_usage_and_index_order() {
    for (provider, dimensions) in [
        (OPENROUTER, 1536),
        (VOYAGE, 2048),
        (OPENROUTER_VOYAGE, 1024),
    ] {
        let model = model(provider, dimensions);
        for purpose in ["query", "document"] {
            let input = json!({"texts":["Synthetic one.","Synthetic two."],"purpose":purpose,"dimensions":dimensions});
            let payload = wire::payload(&model, &input).unwrap();
            if provider == VOYAGE {
                assert_eq!(payload["input_type"], purpose);
                assert_eq!(payload["truncation"], false);
                assert_eq!(payload["output_dimension"], dimensions);
            } else {
                assert_eq!(payload["dimensions"], dimensions);
                if provider == OPENROUTER_VOYAGE {
                    assert_eq!(payload["input_type"], purpose);
                    assert_eq!(payload["provider"]["only"], json!(["voyageai"]));
                }
                assert_eq!(payload["provider"]["allow_fallbacks"], false);
            }
            let reply = wire::decode(
                &model,
                &input,
                &serde_json::to_vec(&response(&model, 2, dimensions)).unwrap(),
                None,
            )
            .unwrap();
            let encoded: Encoded = serde_json::from_value(reply.value).unwrap();
            assert_eq!(encoded.vectors.len(), 2);
            assert_eq!(encoded.vectors[0].len(), dimensions);
            assert!((encoded.vectors[0].iter().map(|v| v * v).sum::<f64>() - 1.0).abs() < 1e-9);
            assert_eq!(
                encoded.usage,
                Some(Usage::Reported {
                    input_tokens: 3,
                    total_tokens: 3
                })
            );
            assert_eq!(reply.cost, Cost::Unknown);
        }
    }
}
#[test]
fn malformed_short_substituted_and_nonfinite_outputs_fail() {
    let model = model(OPENROUTER, 256);
    let input = json!({"texts":["Synthetic."],"purpose":"query","dimensions":256});
    let valid = response(&model, 1, 256);
    for (path, value) in [
        ("model", json!("wrong-model")),
        ("object", json!("wrong")),
        ("data", json!([])),
        (
            "data",
            json!([{"object":"embedding","index":0,"embedding":[1.0,0.0]}]),
        ),
        ("usage", json!({"total_tokens":1000000})),
        ("usage", json!({"total_tokens":0})),
        ("usage", json!({"total_tokens":1,"prompt_tokens":2})),
        ("usage", json!({"total_tokens":2,"cost":-0.1})),
    ] {
        let mut bad = valid.clone();
        bad[path] = value;
        assert!(wire::decode(&model, &input, &serde_json::to_vec(&bad).unwrap(), None).is_err());
    }
    let mut bad = valid.clone();
    bad["data"][0]["index"] = json!(1);
    assert!(wire::decode(&model, &input, &serde_json::to_vec(&bad).unwrap(), None).is_err());
    let two = json!({"texts":["one","two"],"purpose":"document","dimensions":256});
    let mut bad = response(&model, 2, 256);
    bad["data"][0]["index"] = json!(0);
    assert!(wire::decode(&model, &two, &serde_json::to_vec(&bad).unwrap(), None).is_err());
    for value in [f64::NAN, f64::INFINITY, f64::MAX, 0.0] {
        assert!(space::vector(&mut vec![value; 256], 256).is_err());
    }
    assert!(space::vector(&mut vec![1.0; 512], 256).is_err());
    assert!(wire::decode(&model, &input, b"{bad", None).is_err());
}
#[test]
fn an_unsupported_assignment_denies_egress_and_a_missing_or_expired_rate_does_not() {
    use adapters::Adapter;
    let model = model(VOYAGE, 1024);
    let input = json!({"texts":["Synthetic."],"purpose":"document","dimensions":1024});
    // No price is needed to send; without one there is no cost to estimate.
    assert!(ApiEmbedding::voyage(None).sends(&model, &input));
    assert_eq!(ApiEmbedding::voyage(None).estimate(&model, &input), None);
    let rate = RateCard {
        model_revision: model.model_revision.clone(),
        microusd_per_million_tokens: 1000,
        expires_at: time::OffsetDateTime::now_utc() + time::Duration::hours(1),
    };
    assert!(ApiEmbedding::voyage(Some(rate.clone()))
        .estimate(&model, &input)
        .is_some());
    let mut expired = rate;
    expired.expires_at = time::OffsetDateTime::now_utc() - time::Duration::seconds(1);
    let expired = ApiEmbedding::voyage(Some(expired));
    assert!(expired.sends(&model, &input));
    assert_eq!(expired.estimate(&model, &input), None);
    let mut other = model.clone();
    other.endpoint = "https://elsewhere.invalid/v1/embeddings".into();
    assert!(!expired.sends(&other, &input));
    for dimension in [2, 255, 768, 4096] {
        let mut bad = model.clone();
        bad.parameters.insert("dimensions".into(), json!(dimension));
        assert!(space::definition(&bad, 1).is_err());
    }
    let mut bad = model.clone();
    bad.model_revision = "unknown".into();
    assert!(space::definition(&bad, 1).is_err());
    let mut unknown = response(&model, 1, 1024);
    unknown.as_object_mut().unwrap().remove("usage");
    let reply = wire::decode(&model, &input, &serde_json::to_vec(&unknown).unwrap(), None).unwrap();
    assert_eq!(reply.cost, Cost::Unknown);
    assert_eq!(reply.value["usage"]["source"], "unknown");
}

#[test]
fn openrouter_voyage_has_a_separate_space_and_no_implicit_paid_default() {
    use adapters::Adapter;
    let m = model(OPENROUTER_VOYAGE, 1024);
    let input = json!({"texts":["Synthetic."],"purpose":"document","dimensions":1024});
    assert_ne!(m.space, model(VOYAGE, 1024).space);
    assert_ne!(m.space, model(OPENROUTER, 1024).space);
    let rate = RateCard {
        model_revision: m.model_revision.clone(),
        microusd_per_million_tokens: 120_000,
        expires_at: time::OffsetDateTime::now_utc() + time::Duration::hours(1),
    };
    let a = ApiEmbedding::openrouter_voyage(Some(rate));
    assert_eq!(a.catalog()[0].model, OPENROUTER_VOYAGE_MODEL);
    assert!(a.sends(&m, &input));
    assert!(ApiEmbedding::openrouter_voyage(None).sends(&m, &input));
    assert_eq!(
        ApiEmbedding::openrouter_voyage(None).estimate(&m, &input),
        None
    );
    let mut bad = m.clone();
    bad.model = "voyageai/voyage-4".into();
    assert!(!a.sends(&bad, &input));
    let mut body = response(&m, 1, 1024);
    body["usage"]["cost"] = json!(0.000001);
    for alias in [OPENROUTER_VOYAGE_MODEL, "voyage-4-large"] {
        body["model"] = json!(alias);
        let reply = wire::decode(&m, &input, &serde_json::to_vec(&body).unwrap(), None).unwrap();
        assert_eq!(reply.observed_model, OPENROUTER_VOYAGE_MODEL);
    }
    for other in [
        "voyage-4",
        "voyageai/voyage-4",
        "other/voyage-4-large",
        "voyage-4-large-extra",
    ] {
        body["model"] = json!(other);
        assert!(wire::decode(&m, &input, &serde_json::to_vec(&body).unwrap(), None).is_err());
    }
    body["model"] = json!("voyage-4-large");
    assert_eq!(
        wire::decode(&m, &input, &serde_json::to_vec(&body).unwrap(), None)
            .unwrap()
            .cost,
        Cost::Observed { microusd: 1 }
    );
}

#[test]
fn invalid_embedding_diagnostics_name_safe_invariants() {
    let model = model(OPENROUTER, 256);
    let input = json!({"texts":["Synthetic."],"purpose":"query","dimensions":256});
    for (path, value, expected) in [
        (
            "model",
            json!("private provider response"),
            "model_identity",
        ),
        (
            "object",
            json!("private provider response"),
            "response_shape",
        ),
        ("data", json!([]), "vector_count"),
        (
            "data",
            json!([{"object":"embedding","index":0,"embedding":[1.0]}]),
            "vector_dimensions",
        ),
        ("usage", json!({"total_tokens":0}), "token_usage"),
        (
            "usage",
            json!({"total_tokens":2,"cost":-1.0}),
            "reported_cost",
        ),
    ] {
        let mut body = response(&model, 1, 256);
        body[path] = value;
        let error = wire::decode_checked(&model, &input, &serde_json::to_vec(&body).unwrap(), None)
            .err()
            .unwrap();
        assert_eq!(error, expected);
        assert!(!error.contains("private"));
    }
}

#[test]
fn token_usage_failures_keep_class_and_distinguish_safe_accounting_invariants() {
    let m = model(OPENROUTER_VOYAGE, 256);
    let input = json!({"texts":["Synthetic."],"purpose":"query","dimensions":256});
    for (usage, check) in [
        (
            json!({"prompt_tokens":0,"total_tokens":0}),
            "zero_input_tokens",
        ),
        (
            json!({"prompt_tokens":3,"total_tokens":2}),
            "total_below_input_tokens",
        ),
        (
            json!({"prompt_tokens":1000,"total_tokens":1000}),
            "total_above_input_bound",
        ),
    ] {
        let mut body = response(&m, 1, 256);
        body["usage"] = usage;
        let bytes = serde_json::to_vec(&body).unwrap();
        let subtype = wire::decode_checked(&m, &input, &bytes, None)
            .err()
            .unwrap();
        assert_eq!(subtype, "token_usage");
        let adapters::Failure::Reported(report) = wire::failure(&input, &bytes, subtype) else {
            panic!("expected typed diagnostic");
        };
        assert_eq!(report.class, adapters::Class::InvalidOutput);
        assert_eq!(report.subtype, "token_usage");
        assert_eq!(report.check, Some(check));
        let safe = serde_json::to_string(&report).unwrap();
        assert!(!safe.contains("Synthetic"));
        assert!(!safe.contains("prompt_tokens"));
    }
    // Missing usage remains unknown; valid usage remains reported.
    let mut body = response(&m, 1, 256);
    body["usage"] = Value::Null;
    assert!(wire::decode_checked(&m, &input, &serde_json::to_vec(&body).unwrap(), None).is_ok());
    assert!(wire::decode_checked(
        &m,
        &input,
        &serde_json::to_vec(&response(&m, 1, 256)).unwrap(),
        None
    )
    .is_ok());
}
