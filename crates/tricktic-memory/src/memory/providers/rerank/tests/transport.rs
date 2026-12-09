use super::{fixture::*, *};
use crate::memory::{ports::Permit, providers::credentials::Material};
use memory_protocol::memory::jobs::Purpose;

#[tokio::test]
async fn openrouter_voyage_http_routes_auth_and_failure_without_fallback() {
    use axum::{
        http::{HeaderMap, StatusCode},
        routing::post,
        Json, Router,
    };
    for status in [200, 401, 402, 403, 429, 503, 307] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/rerank", listener.local_addr().unwrap());
        let app=Router::new().route("/rerank",post(move |headers:HeaderMap,Json(body):Json<Value>| async move {
            assert!(headers.get("authorization").is_some_and(|h|h.as_bytes()==b"Bearer synthetic-test-only"));
            assert_eq!(body["model"],OPENROUTER_MODEL);
            assert_eq!(body["provider"],json!({"only":["voyageai"],"allow_fallbacks":false,"require_parameters":true}));
            assert_eq!(body["top_n"],2);
            (StatusCode::from_u16(status).unwrap(),Json(json!({"model":"rerank-3",
                "results":[{"index":1,"relevance_score":0.1},{"index":0,"relevance_score":0.9}],"usage":{"total_tokens":10}})))
        }));
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let mut m = model();
        m.provider = OPENROUTER_PROVIDER.into();
        m.model = OPENROUTER_MODEL.into();
        m.model_revision = OPENROUTER_REVISION.into();
        m.endpoint = endpoint.clone();
        m.placement = Placement::SelfHosted;
        let adapter = RerankAdapter::openrouter_voyage(Some(RateCard {
            model_revision: OPENROUTER_REVISION.into(),
            microusd_per_million_tokens: 50_000,
            expires_at: time::OffsetDateTime::now_utc() + time::Duration::hours(1),
        }))
        .at(endpoint);
        let r = Reference {
            scope: scope(),
            fence: fence(),
            purpose: Purpose::Recall,
            workspace_id: None,
            observation_id: None,
            egress_revision: 0,
            sources: vec![],
        };
        let p = Permit {
            reference: &r,
            effect_id: Uuid::new_v4(),
            internal: true,
        };
        let secret = Material(b"synthetic-test-only".to_vec());
        let result = adapter.call(&p, &m, Some(&secret), &input()).await;
        match status {
            200 => assert_eq!(result.unwrap().value["scores"][0]["id"], "b"),
            401 | 403 | 402 | 429 => {
                let class = if matches!(status, 401 | 403) {
                    adapters::Class::Credentials
                } else {
                    adapters::Class::Quota
                };
                assert!(
                    matches!(result, Err(adapters::Failure::Reported(r)) if r.api_status == Some(status) && r.class == class)
                );
            }
            // Any other status is reported with its number, never the body.
            _ => assert!(
                matches!(result, Err(adapters::Failure::Reported(r)) if r.api_status == Some(status))
            ),
        }
        server.abort();
    }
}

async fn fixture(
    reply: Value,
    status: u16,
    attest: bool,
) -> (RerankAdapter, Model, tokio::task::JoinHandle<()>) {
    use axum::{
        http::{HeaderMap, StatusCode},
        routing::post,
        Json, Router,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut model = local_model(attest);
    model.endpoint = format!("http://{}/rerank", listener.local_addr().unwrap());
    let expected = model.clone();
    let app = Router::new().route(
        "/rerank",
        post(move |headers: HeaderMap, Json(input): Json<Value>| {
            let reply = reply.clone();
            let expected = expected.clone();
            async move {
                // Compare synthetic authorization without formatting or logging it.
                assert!(headers
                    .get("authorization")
                    .is_some_and(|h| h.as_bytes() == b"Bearer synthetic-test-only"));
                assert_eq!(input["raw_scores"], false);
                assert_eq!(input["truncate"], false);
                assert!(input.get("documents").is_none());
                assert_eq!(input["texts"].as_array().unwrap().len(), 2);
                let mut headers = HeaderMap::new();
                if attest {
                    headers.insert("x-rerank-model", expected.model.parse().unwrap());
                    headers.insert(
                        "x-rerank-revision",
                        expected.model_revision.parse().unwrap(),
                    );
                }
                (StatusCode::from_u16(status).unwrap(), headers, Json(reply))
            }
        }),
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let adapter = RerankAdapter::tei(
        TeiContract {
            model: model.model.clone(),
            revision: model.model_revision.clone(),
            endpoint: model.endpoint.clone(),
            region: model.region.clone(),
            placement: model.placement,
            require_auth: true,
            attest_weights: attest,
        },
        None,
    )
    .unwrap();
    (adapter, model, server)
}
#[tokio::test]
async fn authenticated_tei_array_jina_envelope_and_weights_attestation() {
    for reply in [
        json!([{"index":1,"score":0.1},{"index":0,"score":0.9}]),
        json!({"results":[{"index":0,"relevance_score":0.9},{"index":1,"relevance_score":0.1}]}),
    ] {
        let (adapter, model, server) = fixture(reply, 200, true).await;
        let r = Reference {
            scope: scope(),
            fence: fence(),
            purpose: Purpose::Recall,
            workspace_id: None,
            observation_id: None,
            egress_revision: 0,
            sources: vec![],
        };
        let permit = Permit {
            reference: &r,
            effect_id: Uuid::new_v4(),
            internal: true,
        };
        let secret = Material(b"synthetic-test-only".to_vec());
        assert!(matches!(
            adapter.call(&permit, &model, None, &input()).await,
            Err(adapters::Failure::Credentials)
        ));
        let result = adapter
            .call(&permit, &model, Some(&secret), &input())
            .await
            .unwrap();
        assert_eq!(result.observed_revision, model.model_revision);
        assert_eq!(result.cost, Cost::Observed { microusd: 0 });
        response(&input(), &result.value).unwrap();
        server.abort();
    }
}
#[tokio::test]
async fn tei_bad_indices_rate_limit_and_auth_failure_are_explicit() {
    for (status, reply, expected) in [
        (
            200,
            json!([{"index":0,"score":0.9},{"index":0,"score":0.1}]),
            adapters::reported(adapters::Class::InvalidOutput, "rerank_response"),
        ),
        (
            200,
            json!([{"index":0,"score":0.9},{"index":9,"score":0.1}]),
            adapters::reported(adapters::Class::InvalidOutput, "rerank_response"),
        ),
        (429, json!({}), adapters::http_status(429)),
        (401, json!({}), adapters::http_status(401)),
        (307, json!({}), adapters::http_status(307)),
    ] {
        let (adapter, model, server) = fixture(reply, status, false).await;
        let r = Reference {
            scope: scope(),
            fence: fence(),
            purpose: Purpose::Recall,
            workspace_id: None,
            observation_id: None,
            egress_revision: 0,
            sources: vec![],
        };
        let p = Permit {
            reference: &r,
            effect_id: Uuid::new_v4(),
            internal: true,
        };
        let secret = Material(b"synthetic-test-only".to_vec());
        assert!(
            matches!(adapter.call(&p,&model,Some(&secret),&input()).await,Err(e) if std::mem::discriminant(&e)==std::mem::discriminant(&expected))
        );
        server.abort();
    }
}
#[tokio::test]
async fn learned_tei_without_weights_attestation_is_rejected() {
    let (_, mut model, server) = fixture(
        json!([{"index":0,"score":0.9},{"index":1,"score":0.1}]),
        200,
        false,
    )
    .await;
    model.model = local_model(true).model;
    model.model_revision = local_model(true).model_revision;
    let adapter = RerankAdapter::tei(
        TeiContract {
            model: model.model.clone(),
            revision: model.model_revision.clone(),
            endpoint: model.endpoint.clone(),
            region: model.region.clone(),
            placement: model.placement,
            require_auth: true,
            attest_weights: true,
        },
        None,
    )
    .unwrap();
    let r = Reference {
        scope: scope(),
        fence: fence(),
        purpose: Purpose::Recall,
        workspace_id: None,
        observation_id: None,
        egress_revision: 0,
        sources: vec![],
    };
    let p = Permit {
        reference: &r,
        effect_id: Uuid::new_v4(),
        internal: true,
    };
    let secret = Material(b"synthetic-test-only".to_vec());
    assert!(matches!(
        adapter.call(&p, &model, Some(&secret), &input()).await,
        Err(adapters::Failure::Reported(adapters::Report {
            class: adapters::Class::InvalidOutput,
            ..
        }))
    ));
    server.abort();
}

#[tokio::test]
async fn incumbent_and_learned_tei_share_registration_without_model_substitution() {
    let (incumbent, m1, s1) = fixture(
        json!([{"index":0,"score":0.9},{"index":1,"score":0.1}]),
        200,
        false,
    )
    .await;
    let (learned, m2, s2) = fixture(
        json!([{"index":0,"score":0.8},{"index":1,"score":0.2}]),
        200,
        true,
    )
    .await;
    let contracts = [(&m1, false), (&m2, true)]
        .into_iter()
        .map(|(m, attest)| {
            (
                TeiContract {
                    model: m.model.clone(),
                    revision: m.model_revision.clone(),
                    endpoint: m.endpoint.clone(),
                    region: m.region.clone(),
                    placement: m.placement,
                    require_auth: true,
                    attest_weights: attest,
                },
                None,
            )
        })
        .collect();
    let group = TeiAdapters::new(contracts).unwrap();
    assert_eq!(
        group.catalog().len(),
        incumbent.catalog().len() + learned.catalog().len()
    );
    let r = Reference {
        scope: scope(),
        fence: fence(),
        purpose: Purpose::Recall,
        workspace_id: None,
        observation_id: None,
        egress_revision: 0,
        sources: vec![],
    };
    let p = Permit {
        reference: &r,
        effect_id: Uuid::new_v4(),
        internal: true,
    };
    let secret = Material(b"synthetic-test-only".to_vec());
    for m in [&m1, &m2] {
        let result = group.call(&p, m, Some(&secret), &input()).await.unwrap();
        assert_eq!(result.observed_model, m.model);
        assert_eq!(result.observed_revision, m.model_revision);
    }
    let mut wrong = m1;
    wrong.endpoint = m2.endpoint;
    assert!(matches!(
        group.call(&p, &wrong, Some(&secret), &input()).await,
        Err(adapters::Failure::Unavailable)
    ));
    s1.abort();
    s2.abort();
}
