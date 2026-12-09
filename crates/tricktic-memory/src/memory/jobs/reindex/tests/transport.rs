use super::*;
#[tokio::test]
async fn recorded_http_provider_roles_usage_auth_and_rate_limits() {
    for provider in [embeddings::OPENROUTER, embeddings::VOYAGE] {
        let seen = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
        let behavior = Arc::new(AtomicUsize::new(0));
        let record = seen.clone();
        let failure = behavior.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/embeddings", listener.local_addr().unwrap());
        let app=axum::Router::new().route("/embeddings",axum::routing::post(move |headers:axum::http::HeaderMap,axum::Json(input):axum::Json<Value>| {
            let record=record.clone();let failure=failure.clone();async move {
                assert_eq!(headers["authorization"],"Bearer synthetic-embedding-key");
                record.lock().unwrap().push(input.clone());
                if failure.load(Ordering::SeqCst)>=400 {return (axum::http::StatusCode::from_u16(failure.load(Ordering::SeqCst) as u16).unwrap(),axum::Json(json!({"error":"synthetic private refusal"})));}
                if failure.load(Ordering::SeqCst)==2 {return (axum::http::StatusCode::OK,axum::Json(json!({"private":"synthetic private error body"})));}
                let dimensions=input["dimensions"].as_u64().or_else(||input["output_dimension"].as_u64()).unwrap() as usize;
                let data=input["input"].as_array().unwrap().iter().enumerate().map(|(i,_)|json!({"object":"embedding","index":i,"embedding":vec![1.0;dimensions]})).collect::<Vec<_>>();
                (axum::http::StatusCode::OK,axum::Json(json!({"object":"list","model":input["model"],"data":data,"usage":{"total_tokens":3}})))
            }
        }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let rate = embeddings::RateCard {
            model_revision: embeddings::revision(provider).unwrap().into(),
            microusd_per_million_tokens: 10000,
            expires_at: time::OffsetDateTime::now_utc() + time::Duration::hours(1),
        };
        let api = if provider == embeddings::OPENROUTER {
            embeddings::ApiEmbedding::openrouter(Some(rate))
        } else {
            embeddings::ApiEmbedding::voyage(Some(rate))
        }
        .at(endpoint);
        let f = Fixture::with_adapter(1, Some(Arc::new(api))).await;
        let revision = f.ready(512).await;
        let run = id(&f.activate(revision).await);
        f.drain().await;
        assert_eq!(f.status(run).await["state"], "ready");
        let requests = seen.lock().unwrap().clone();
        assert_eq!(requests.len(), 2);
        if provider == embeddings::VOYAGE {
            assert!(requests.iter().all(|r| r["input_type"] == "document"
                && r["truncation"] == false
                && r["output_dtype"] == "float"));
        } else {
            assert!(requests
                .iter()
                .all(|r| r["encoding_format"] == "float"
                    && r["provider"]["allow_fallbacks"] == false));
        }
        let usage: Vec<Value> = sqlx::query_scalar(
            "SELECT response FROM memory_provider_usage WHERE state='succeeded'",
        )
        .fetch_all(&f.pool)
        .await
        .unwrap();
        assert!(usage.iter().all(|v| v["usage"]["source"] == "reported"));
        behavior.store(429, Ordering::SeqCst);
        let active:(i64,Value)=sqlx::query_as("SELECT revision,active FROM memory_provider_assignments WHERE binding_id=$1 AND surface='memory.embedding'").bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
        let draft = f
            .provider(
                "PATCH",
                "/settings/model-surfaces/memory.embedding/assignment",
                active.0,
                json!({"action":"draft","assignment":active.1}),
            )
            .await;
        for status in [402, 429, 401, 403, 422, 503] {
            behavior.store(status, Ordering::SeqCst);
            let before = seen.lock().unwrap().len();
            let connection = f
                .provider(
                    "POST",
                    "/settings/model-surfaces/memory.embedding/test",
                    draft["revision"].as_i64().unwrap(),
                    Value::Null,
                )
                .await;
            assert_eq!(connection["verified"], false);
            assert_eq!(
                seen.lock().unwrap().len(),
                before + 1,
                "sent refusal must never retry"
            );
            let failure: Value = sqlx::query_scalar(
                "SELECT failure FROM memory_provider_usage ORDER BY created_at DESC LIMIT 1",
            )
            .fetch_one(&f.pool)
            .await
            .unwrap();
            assert_eq!(failure["api_status"], status);
            assert_eq!(
                failure["class"],
                match status {
                    402 | 429 => "quota",
                    401 | 403 => "credentials",
                    422 => "rejected",
                    _ => "unavailable",
                }
            );
            assert!(!failure.to_string().contains("synthetic private"));
        }
        behavior.store(2, Ordering::SeqCst);
        let malformed = f
            .provider(
                "POST",
                "/settings/model-surfaces/memory.embedding/test",
                draft["revision"].as_i64().unwrap(),
                Value::Null,
            )
            .await;
        assert_eq!(malformed["verified"], false);
        let failure: Value = sqlx::query_scalar(
            "SELECT failure FROM memory_provider_usage ORDER BY created_at DESC LIMIT 1",
        )
        .fetch_one(&f.pool)
        .await
        .unwrap();
        assert_eq!(failure["class"], "invalid_output");
        assert_eq!(failure["subtype"], "response_shape");
        assert!(!failure.to_string().contains("synthetic private"));
        server.abort();
    }
}

#[tokio::test]
async fn measured_tail_fixture_reduces_embedding_failures_without_extra_sends() {
    let controlled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (arrived, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let calls = Arc::new(AtomicUsize::new(0));
    let controlled_server = controlled.clone();
    let c = calls.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/embeddings", listener.local_addr().unwrap());
    let app=axum::Router::new().route("/embeddings",axum::routing::post(move |axum::Json(input):axum::Json<Value>| {
        let controlled=controlled_server.clone(); let arrived=arrived.clone(); let c=c.clone(); async move {
            c.fetch_add(1,Ordering::SeqCst);
            if controlled.load(Ordering::SeqCst) {
                let (release, wait) = tokio::sync::oneshot::channel::<()>();
                arrived.send(release).unwrap();
                let _ = wait.await;
            }
            let dimensions=input["dimensions"].as_u64().unwrap() as usize;
            let data=input["input"].as_array().unwrap().iter().enumerate().map(|(i,_)|json!({"object":"embedding","index":i,"embedding":vec![1.0;dimensions]})).collect::<Vec<_>>();
            axum::Json(json!({"object":"list","model":input["model"],"data":data,"usage":{"total_tokens":3}}))
        }
    }));
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let api = embeddings::ApiEmbedding::openrouter(None).at(endpoint);
    let f = Fixture::with_adapter(1, Some(Arc::new(api))).await;
    let _clock = crate::memory::retrieval::timing::test_clock::pause().await;
    let (reference, space) = super::query::serving(&f).await;
    controlled.store(true, Ordering::SeqCst);
    let before = calls.load(Ordering::SeqCst);
    let mut failures = vec![];
    for limit in [1000, crate::memory::retrieval::STAGE_MS] {
        let mut count = 0;
        for milliseconds in [400, 600, 1100, 1150] {
            // Every sample reaches real HTTP before the test advances time.
            // On timeout stop at dispatch expiry, leaving its accounting reserve
            // available; host socket/SQL latency never consumes simulated time.
            let query = format!("synthetic latency {limit} {milliseconds}");
            let call = f
                .providers
                .query_embedding_bounded(&reference, &space, &query, limit);
            let dispatch_ms = limit - (limit / 10).min(50);
            let delay = async {
                let release = requests.recv().await.unwrap();
                tokio::time::advance(std::time::Duration::from_millis(
                    milliseconds.min(dispatch_ms + 1),
                ))
                .await;
                if milliseconds < dispatch_ms {
                    release.send(()).unwrap();
                    None
                } else {
                    Some(release)
                }
            };
            let (result, outstanding) = tokio::join!(call, delay);
            if let Some(release) = outstanding {
                // The request has already timed out and settled. Release its
                // handler so it cannot leak a barrier into the next sample.
                let _ = release.send(());
            }
            if let Err(error) = &result {
                assert_eq!(error, &crate::memory::providers::registry::Error::Timeout);
            }
            count += usize::from(result.is_err());
        }
        failures.push(count);
    }
    assert_eq!(
        failures,
        vec![2, 0],
        "old/new failures in four synthetic calls"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst) - before,
        8,
        "no retry of a sent request"
    );
    let missing:i64=sqlx::query_scalar("SELECT count(*) FROM memory_provider_usage WHERE purpose='recall' AND state='failed' AND failure->>'class' IS NULL").fetch_one(&f.pool).await.unwrap();
    assert_eq!(missing, 0);
    server.abort();
    tokio::time::resume();
}
