use super::{openrouter::*, *};
use axum::{extract::State as Shared, http::HeaderMap, routing::get, Json, Router};
use serde_json::{json, Value};
use std::sync::atomic::AtomicUsize;

pub(crate) fn listed(model: &str, structured: bool, price: Option<(u64, u64)>) -> Listed {
    Listed {
        kind: Kind::Generation,
        model: model.into(),
        revision: format!("{model}-r1"),
        name: format!("Fixture {model}"),
        structured_output: structured,
        price: price.map(|(input, output)| Price {
            input_microusd_per_million_tokens: input,
            output_microusd_per_million_tokens: output,
        }),
    }
}
/// A provider list held in memory. `fail` makes every fetch unavailable.
#[derive(Default)]
pub(crate) struct Fixed {
    pub public: Mutex<Vec<Listed>>,
    pub account: Mutex<Vec<Listed>>,
    pub fail: AtomicBool,
    pub refuse: AtomicBool,
    pub price_fetches: AtomicUsize,
    pub account_fetches: AtomicUsize,
}
#[async_trait::async_trait]
impl Source for Fixed {
    fn credential(&self) -> &'static str {
        crate::memory::providers::credentials::OPENROUTER
    }
    async fn prices(&self) -> Result<Vec<Listed>, Unlisted> {
        self.price_fetches.fetch_add(1, Ordering::SeqCst);
        if self.fail.load(Ordering::SeqCst) {
            return Err(Unlisted::Unavailable);
        }
        Ok(self.public.lock().unwrap().clone())
    }
    async fn account(&self, _: &Material) -> Result<Vec<Listed>, Unlisted> {
        self.account_fetches.fetch_add(1, Ordering::SeqCst);
        if self.refuse.load(Ordering::SeqCst) {
            return Err(Unlisted::Credentials);
        }
        if self.fail.load(Ordering::SeqCst) {
            return Err(Unlisted::Unavailable);
        }
        Ok(self.account.lock().unwrap().clone())
    }
}
pub(crate) fn book(source: Arc<Fixed>) -> Book {
    Book::new(BTreeMap::from([(
        SOURCE.to_owned(),
        source as Arc<dyn Source>,
    )]))
}

#[test]
fn provider_prices_convert_exactly_and_never_round_down() {
    for (text, expected) in [
        ("0.00000012", Some(120_000)),
        ("0.000001", Some(1_000_000)),
        ("0.0000027", Some(2_700_000)),
        ("0", Some(0)),
        ("0.0000000000001", Some(1)),
        ("0.00000000000010", Some(1)),
        ("2", Some(2_000_000_000_000)),
        ("-1", None),
        ("1e-7", None),
        ("", None),
        (".5", None),
        ("99999999", None),
    ] {
        assert_eq!(per_million(&json!(text)), expected, "{text}");
    }
    assert_eq!(per_million(&json!(0.5)), None);
}
#[test]
fn a_list_keeps_structured_output_and_price_and_skips_what_it_cannot_bound() {
    let body = json!({"data":[
        {"id":"vendor/writer","canonical_slug":"vendor/writer-20260101","name":"Writer",
            "supported_parameters":["max_tokens","structured_outputs"],
            "pricing":{"prompt":"0.000001","completion":"0.000002","input_cache_read":"0.0000001"}},
        {"id":"vendor/plain","supported_parameters":["max_tokens"],"pricing":{"prompt":"0.000001","completion":"0.000002"}},
        {"id":"vendor/router","supported_parameters":["structured_outputs"],"pricing":{"prompt":"-1","completion":"-1"}},
        {"id":"vendor/per-request","supported_parameters":["structured_outputs"],"pricing":{"prompt":"0.000001","completion":"0.000002","request":"0.01"}},
        {"id":"vendor/unpriced","supported_parameters":["structured_outputs"]},
        {"id":"has space","pricing":{"prompt":"0","completion":"0"}},
        {"name":"no id"}
    ]});
    let models = parse(&serde_json::to_vec(&body).unwrap(), Kind::Generation).unwrap();
    assert_eq!(
        models.iter().map(|m| m.model.as_str()).collect::<Vec<_>>(),
        [
            "vendor/writer",
            "vendor/plain",
            "vendor/router",
            "vendor/per-request",
            "vendor/unpriced"
        ]
    );
    assert_eq!(models[0].revision, "vendor/writer-20260101");
    assert!(models[0].structured_output);
    assert_eq!(
        models[0].price,
        Some(Price {
            input_microusd_per_million_tokens: 1_000_000,
            output_microusd_per_million_tokens: 2_000_000
        })
    );
    assert_eq!(models[1].revision, "vendor/plain");
    assert!(!models[1].structured_output);
    assert!(models[2..].iter().all(|m| m.price.is_none()));
    assert!(parse(b"not json", Kind::Generation).is_err());
    assert!(parse(br#"{"models":[]}"#, Kind::Generation).is_err());
}
#[tokio::test]
async fn prices_refresh_on_use_and_a_failed_refresh_keeps_the_last_list() {
    let source = Arc::new(Fixed::default());
    *source.public.lock().unwrap() = vec![listed("vendor/writer", true, Some((1, 2)))];
    let book = book(source.clone());
    assert!(book.listed(SOURCE, "vendor/writer").is_none());
    // First use fetches; a current list is not fetched again.
    book.ready(true).await;
    book.ready(true).await;
    assert_eq!(source.price_fetches.load(Ordering::SeqCst), 1);
    assert_eq!(
        book.listed(SOURCE, "vendor/writer").unwrap().price.unwrap(),
        Price {
            input_microusd_per_million_tokens: 1,
            output_microusd_per_million_tokens: 2
        }
    );
    // A new price replaces the old one; an outage changes nothing.
    *source.public.lock().unwrap() = vec![listed("vendor/writer", true, Some((3, 4)))];
    assert!(book.refresh().await);
    assert_eq!(
        book.listed(SOURCE, "vendor/writer")
            .unwrap()
            .price
            .unwrap()
            .input_microusd_per_million_tokens,
        3
    );
    source.fail.store(true, Ordering::SeqCst);
    assert!(!book.refresh().await);
    assert!(book.listed(SOURCE, "vendor/writer").is_some());
    // The failure was just attempted, so the next use does not hammer the provider.
    book.ready(true).await;
    assert_eq!(source.price_fetches.load(Ordering::SeqCst), 3);
}
#[tokio::test]
async fn account_list_is_cached_briefly_and_reports_stale_refused_and_unavailable() {
    let source = Arc::new(Fixed::default());
    *source.account.lock().unwrap() = vec![listed("vendor/writer", true, Some((1, 2)))];
    let book = book(source.clone());
    let (tenant, other) = (Uuid::new_v4(), Uuid::new_v4());
    let key = Material(b"fixture-only".to_vec());
    let first = book.account(tenant, SOURCE, &key, false).await;
    assert_eq!(first.state, State::Listed);
    assert_eq!(first.models.len(), 1);
    let again = book.account(tenant, SOURCE, &key, false).await;
    assert_eq!(again.listed_at, first.listed_at);
    assert_eq!(source.account_fetches.load(Ordering::SeqCst), 1);
    // The account's list also carries its prices.
    assert!(book.listed(SOURCE, "vendor/writer").is_some());
    // Another account never reads this account's list.
    source.fail.store(true, Ordering::SeqCst);
    let unknown = book.account(other, SOURCE, &key, false).await;
    assert_eq!(unknown.state, State::Unavailable);
    assert!(unknown.models.is_empty());
    // A forced refresh during an outage says so and keeps the last list.
    let stale = book.account(tenant, SOURCE, &key, true).await;
    assert_eq!(stale.state, State::Stale);
    assert_eq!(stale.models.len(), 1);
    source.refuse.store(true, Ordering::SeqCst);
    let refused = book.account(tenant, SOURCE, &key, true).await;
    assert_eq!(refused.state, State::Credentials);
    assert!(refused.models.is_empty());
    assert_eq!(
        book.account(tenant, "unknown-source", &key, false)
            .await
            .state,
        State::Unavailable
    );
}
/// EX-249: a request reads the answer its pre-transaction fetch got, and
/// that read never asks the provider.
#[tokio::test]
async fn the_last_answer_is_read_without_asking_the_provider() {
    let source = Arc::new(Fixed::default());
    *source.account.lock().unwrap() = vec![listed("vendor/writer", true, None)];
    let book = book(source.clone());
    let (tenant, other) = (Uuid::new_v4(), Uuid::new_v4());
    let key = Material(b"fixture-only".to_vec());
    assert_eq!(book.answered(tenant, SOURCE).state, State::Unavailable);
    assert_eq!(source.account_fetches.load(Ordering::SeqCst), 0);
    book.account(tenant, SOURCE, &key, false).await;
    let held = book.answered(tenant, SOURCE);
    assert_eq!((held.state, held.models.len()), (State::Listed, 1));
    assert_eq!(book.answered(other, SOURCE).state, State::Unavailable);
    source.refuse.store(true, Ordering::SeqCst);
    book.account(tenant, SOURCE, &key, true).await;
    assert_eq!(book.answered(tenant, SOURCE).state, State::Credentials);
    assert_eq!(source.account_fetches.load(Ordering::SeqCst), 2);
}
#[tokio::test]
async fn a_shipped_model_has_a_price_only_while_its_provider_lists_one() {
    let source = Arc::new(Fixed::default());
    let book = book(source.clone());
    let quote = Quote::new(book.clone(), (SOURCE, "vendor/search"));
    // Nothing was listed yet and the release ships no price.
    assert_eq!(quote.microusd_per_million_tokens(), None);
    let mut search = listed("vendor/search", false, Some((120_000, 0)));
    search.kind = Kind::Embedding;
    *source.public.lock().unwrap() = vec![search.clone()];
    book.refresh().await;
    assert_eq!(quote.microusd_per_million_tokens(), Some(120_000));
    // A provider that lists the model without a price does not make it free:
    // its cost is unknown.
    search.price = Some(Price {
        input_microusd_per_million_tokens: 0,
        output_microusd_per_million_tokens: 0,
    });
    *source.public.lock().unwrap() = vec![search];
    book.refresh().await;
    assert_eq!(quote.microusd_per_million_tokens(), None);
}

#[derive(Default)]
struct Server {
    hits: Mutex<Vec<String>>,
    down: AtomicBool,
}
async fn serve(
    Shared(s): Shared<Arc<Server>>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> (axum::http::StatusCode, Json<Value>) {
    s.hits.lock().unwrap().push(uri.path().to_owned());
    if s.down.load(Ordering::SeqCst) {
        return (axum::http::StatusCode::BAD_GATEWAY, Json(json!({})));
    }
    let entry = |id: &str| {
        json!({"id":id,"canonical_slug":format!("{id}-20260101"),"name":id,
        "supported_parameters":["structured_outputs"],"pricing":{"prompt":"0.000001","completion":"0.000002"}})
    };
    match uri.path() {
        "/api/v1/models" => (
            axum::http::StatusCode::OK,
            Json(json!({"data":[entry("vendor/writer"),entry("vendor/judge")]})),
        ),
        "/api/v1/embeddings/models" => (
            axum::http::StatusCode::OK,
            Json(
                json!({"data":[{"id":"vendor/search","pricing":{"prompt":"0.00000012","completion":"0"}}]}),
            ),
        ),
        "/api/v1/models/user" => {
            if headers.get("authorization").and_then(|v| v.to_str().ok())
                != Some("Bearer fixture-only-key")
            {
                return (
                    axum::http::StatusCode::UNAUTHORIZED,
                    Json(json!({"error":"SYNTHETIC_PRIVATE_DIAGNOSTIC"})),
                );
            }
            (
                axum::http::StatusCode::OK,
                Json(json!({"data":[entry("vendor/writer")]})),
            )
        }
        _ => (axum::http::StatusCode::NOT_FOUND, Json(json!({}))),
    }
}
#[tokio::test]
async fn openrouter_lists_public_prices_and_the_account_models_with_its_key() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/v1", listener.local_addr().unwrap());
    let server = Arc::new(Server::default());
    let app = Router::new()
        .fallback(get(serve))
        .with_state(server.clone());
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let source = OpenRouter::at(base);
    let prices = source.prices().await.unwrap();
    assert_eq!(prices.len(), 3);
    let search = prices.iter().find(|m| m.model == "vendor/search").unwrap();
    assert_eq!(search.kind, Kind::Embedding);
    assert_eq!(
        search.price.unwrap().input_microusd_per_million_tokens,
        120_000
    );
    let account = source
        .account(&Material(b"fixture-only-key".to_vec()))
        .await
        .unwrap();
    assert_eq!(account.len(), 1);
    assert_eq!(account[0].model, "vendor/writer");
    assert_eq!(account[0].revision, "vendor/writer-20260101");
    assert_eq!(
        source.account(&Material(b"wrong".to_vec())).await,
        Err(Unlisted::Credentials)
    );
    assert_eq!(
        *server.hits.lock().unwrap(),
        [
            "/api/v1/models",
            "/api/v1/embeddings/models",
            "/api/v1/models/user",
            "/api/v1/models/user"
        ]
    );
    server.down.store(true, Ordering::SeqCst);
    assert_eq!(source.prices().await, Err(Unlisted::Unavailable));
    assert_eq!(
        source
            .account(&Material(b"fixture-only-key".to_vec()))
            .await,
        Err(Unlisted::Unavailable)
    );
    task.abort();
}
