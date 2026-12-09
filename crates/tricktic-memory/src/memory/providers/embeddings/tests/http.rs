use super::*;
use crate::memory::{ports::Permit, providers::credentials::Material};
use adapters::Adapter;
use memory_protocol::{memory::jobs::Reference, Uuid};

#[tokio::test]
async fn openrouter_voyage_http_auth_roles_and_large_native_batch() {
    use axum::{http::HeaderMap, routing::post, Json, Router};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/embeddings", listener.local_addr().unwrap());
    let mut m = model(OPENROUTER_VOYAGE, 2048);
    m.endpoint = endpoint.clone();
    m.placement = Placement::SelfHosted;
    m.space = Some(space::identity(&m).unwrap());
    let expected = m.clone();
    let app = Router::new().route(
        "/embeddings",
        post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let expected = expected.clone();
            async move {
                assert!(headers
                    .get("authorization")
                    .is_some_and(|h| h.as_bytes() == b"Bearer synthetic-test-only"));
                assert_eq!(body["model"], OPENROUTER_VOYAGE_MODEL);
                assert_eq!(body["dimensions"], 2048);
                assert!(matches!(
                    body["input_type"].as_str(),
                    Some("query" | "document")
                ));
                assert_eq!(
                    body["provider"],
                    json!({"only":["voyageai"],"allow_fallbacks":false,"require_parameters":true})
                );
                let mut result = response(&expected, 8, 2048);
                result["model"] = json!("voyage-4-large");
                for d in result["data"].as_array_mut().unwrap() {
                    d["embedding"] = json!(vec![0.0123456789; 2048]);
                }
                assert!(serde_json::to_vec(&result).unwrap().len() > 65536);
                Json(result)
            }
        }),
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let adapter = ApiEmbedding::openrouter_voyage(Some(RateCard {
        model_revision: m.model_revision.clone(),
        microusd_per_million_tokens: 120_000,
        expires_at: time::OffsetDateTime::now_utc() + time::Duration::hours(1),
    }))
    .at(endpoint);
    let id = Uuid::new_v4();
    let reference:Reference=serde_json::from_value(json!({"scope":{
        "tenant_id":id,"actor_id":id,"installation_id":id,"authority_id":id,"authority_epoch":1,
        "binding_id":id,"binding_revision":1,"repository_id":null,"scope_type":"global_user",
        "upstream_owner_id":"fixture","upstream_project_id":"fixture","actor_kind":"owner",
        "grant_revision":1,"capabilities":["recall"],"sensitivities":["normal"],"read_only":false},
        "fence":{"policy_epochs":[1],"permission_revision":1,"deletion_watermark":0,"mode":"learn","paused":false},
        "purpose":"setup","workspace_id":null,"observation_id":null,"egress_revision":0,"sources":[]})).unwrap();
    let p = Permit {
        reference: &reference,
        effect_id: Uuid::new_v4(),
        internal: true,
    };
    let secret = Material(b"synthetic-test-only".to_vec());
    for purpose in ["query", "document"] {
        let input = json!({"texts":vec!["Synthetic.";8],"purpose":purpose,"dimensions":2048});
        assert!(matches!(
            adapter.call(&p, &m, None, &input).await,
            Err(adapters::Failure::Credentials)
        ));
        let reply = adapter.call(&p, &m, Some(&secret), &input).await.unwrap();
        assert_eq!(reply.value["vectors"].as_array().unwrap().len(), 8);
        assert_eq!(reply.value["space"], json!(m.space));
    }
    server.abort();
}
