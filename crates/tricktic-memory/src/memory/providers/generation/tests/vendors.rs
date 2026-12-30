//! EX-34: every direct vendor against a local fake of its API. No request
//! leaves this host and no paid call is made.
use super::*;
use crate::memory::providers::catalog;
use crate::memory::providers::registry::adapters::Adapter;
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
    Json, Router,
};
use fixture::Fixture;

const KEY: &str = "fixture-vendor-key";
const OK: usize = 0;
const INVALID_KEY: usize = 1;
const QUOTA: usize = 2;
const MALFORMED: usize = 3;
const SLOW: usize = 4;
const GATEWAY_TIMEOUT: usize = 5;
const REFUSAL: usize = 6;
const OTHER_MODEL: usize = 7;
const SNAPSHOT: usize = 8;
const NO_USAGE: usize = 9;
const INVALID_USAGE: usize = 10;
const FORMATION: usize = 11;
const INVALID_FORMATION: usize = 12;
/// EX-270: an answer cut off at the output ceiling, after one or no fact.
const TRUNCATED: usize = 13;
const TRUNCATED_EARLY: usize = 14;

#[derive(Default)]
struct FakeVendors {
    behavior: AtomicUsize,
    generations: AtomicUsize,
    listings: AtomicUsize,
    bodies: std::sync::Mutex<Vec<Value>>,
    anthropic_error: std::sync::Mutex<Option<Value>>,
}
/// The key exactly as each vendor's API expects it.
fn authorized(vendor: Vendor, headers: &HeaderMap) -> bool {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    match vendor {
        Vendor::OpenAi | Vendor::Grok => header("authorization") == Some(&format!("Bearer {KEY}")),
        Vendor::Gemini => header("x-goog-api-key") == Some(KEY),
        Vendor::Anthropic => {
            header("x-api-key") == Some(KEY) && header("anthropic-version") == Some("2023-06-01")
        }
    }
}
/// A model every fake key lists that nobody reviewed and nothing names.
const NEW_MODEL: &str = "fixture-model-released-today";
/// The model each fixture starts on: one of the vendor's current models.
fn known(vendor: Vendor) -> &'static str {
    match vendor {
        Vendor::OpenAi => "gpt-4.1-mini",
        Vendor::Gemini => "gemini-3.8-flash",
        Vendor::Grok => "grok-4.3",
        Vendor::Anthropic => "claude-haiku-5-5",
    }
}
/// The key's own model list in each vendor's shape: a current model, one
/// released today, and nothing else.
fn list(vendor: Vendor, s: &FakeVendors, headers: &HeaderMap) -> (StatusCode, Json<Value>) {
    s.listings.fetch_add(1, Ordering::SeqCst);
    let status = match s.behavior.load(Ordering::SeqCst) {
        QUOTA => StatusCode::TOO_MANY_REQUESTS,
        _ if authorized(vendor, headers) => StatusCode::OK,
        _ => StatusCode::UNAUTHORIZED,
    };
    if status != StatusCode::OK {
        return (status, Json(Value::Null));
    }
    let models = [known(vendor).to_owned(), NEW_MODEL.to_owned()];
    let body = match vendor {
        Vendor::Gemini => json!({"models":models.iter().map(|m| json!({
            "name":format!("models/{m}"),"displayName":format!("Fixture {m}"),
            "supportedGenerationMethods":["generateContent"]})).collect::<Vec<_>>()}),
        Vendor::Anthropic => json!({"data":models.iter().map(|m| json!({
            "type":"model","id":m,"display_name":format!("Fixture {m}")})).collect::<Vec<_>>()}),
        Vendor::OpenAi | Vendor::Grok => json!({"object":"list","data":models.iter()
            .map(|m| json!({"id":m,"object":"model"})).collect::<Vec<_>>()}),
    };
    (status, Json(body))
}
async fn generate(
    vendor: Vendor,
    s: &FakeVendors,
    headers: &HeaderMap,
    model: &str,
    body: Value,
) -> (StatusCode, Json<Value>) {
    s.generations.fetch_add(1, Ordering::SeqCst);
    s.bodies.lock().unwrap().push(body.clone());
    let behavior = s.behavior.load(Ordering::SeqCst);
    if vendor == Vendor::Anthropic {
        if let Some(error) = s.anthropic_error.lock().unwrap().clone() {
            return (StatusCode::BAD_REQUEST, Json(error));
        }
    }
    let private = Json(json!({"error":{"message":"SYNTHETIC_PRIVATE_DIAGNOSTIC"}}));
    match behavior {
        QUOTA => return (StatusCode::TOO_MANY_REQUESTS, private),
        GATEWAY_TIMEOUT => return (StatusCode::GATEWAY_TIMEOUT, private),
        INVALID_KEY => return (StatusCode::UNAUTHORIZED, private),
        _ if !authorized(vendor, headers) => return (StatusCode::UNAUTHORIZED, private),
        SLOW => tokio::time::sleep(Duration::from_secs(3)).await,
        _ => {}
    }
    let (prompt, evidence) = match vendor {
        Vendor::OpenAi => (&body["instructions"], &body["input"][0]["content"]),
        Vendor::Grok => (
            &body["messages"][0]["content"],
            &body["messages"][1]["content"],
        ),
        Vendor::Gemini => (
            &body["systemInstruction"]["parts"][0]["text"],
            &body["contents"][0]["parts"][0]["text"],
        ),
        Vendor::Anthropic => (&body["system"], &body["messages"][0]["content"]),
    };
    let mode = Mode::ALL
        .into_iter()
        .find(|m| prompts::prompt(*m) == prompt.as_str().unwrap())
        .unwrap();
    let evidence: Value = serde_json::from_str(evidence.as_str().unwrap()).unwrap();
    if vendor == Vendor::Anthropic {
        let knowledge = body.pointer(
            "/output_config/format/schema/properties/facts/items/properties/knowledge/anyOf",
        );
        // Reproduce the live schema-class refusal using the old repeated
        // formation objects. This is a fixture, not a vendor-wide size limit.
        if knowledge.and_then(Value::as_array).is_some_and(|variants| {
            variants
                .iter()
                .filter(|v| v["properties"].get("evidence").is_some())
                .count()
                > 1
        }) {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":{"type":"invalid_request_error",
                "message":"schema too complex"}})),
            );
        }
    }
    let text = if behavior == MALFORMED {
        "SYNTHETIC_PRIVATE_DIAGNOSTIC".to_owned()
    } else if mode == Mode::Distill && matches!(behavior, FORMATION | INVALID_FORMATION) {
        let label = if behavior == INVALID_FORMATION {
            "cause_effect/accepted"
        } else {
            "decision/accepted"
        };
        json!({"facts":[{"title":"Checkouts","content":"Use isolated checkouts.","summary":"","tags":[],"kind":"semantic",
            "knowledge":{"version":"memory.formation.v1","category_state":label,"subject":"Checkouts",
                "claim":"Use isolated checkouts.","reasons":["Separate changes"],"alternatives":[],"conditions":[],
                "exceptions":[],"steps":[],"evidence":[{"source_id":"setup","quote":"Use isolated checkouts."}]}}]}).to_string()
    } else if mode == Mode::Distill && matches!(behavior, TRUNCATED | TRUNCATED_EARLY) {
        let fact = |n: usize| {
            json!({"title":format!("Lesson {n}"),"content":format!("Synthetic lesson {n}."),
            "summary":"","tags":[],"kind":"semantic","knowledge":null})
        };
        let whole = json!({"facts":[fact(1),fact(2)]}).to_string();
        let cut = whole.find("Lesson 2").unwrap();
        whole[..if behavior == TRUNCATED { cut } else { 20 }].to_owned()
    } else {
        fake_output(&json!(Request::new(mode, evidence))).to_string()
    };
    let model = match behavior {
        OTHER_MODEL => "another-model".to_owned(),
        SNAPSHOT => format!("{model}-2026-10-01"),
        _ => model.to_owned(),
    };
    let refused = behavior == REFUSAL;
    let reply = match vendor {
        Vendor::OpenAi => {
            let part = if refused {
                json!({"type":"refusal","refusal":"SYNTHETIC_PRIVATE_DIAGNOSTIC"})
            } else {
                json!({"type":"output_text","text":text})
            };
            json!({"model":model,"status":"completed","error":null,"incomplete_details":null,
                "output":[{"type":"reasoning","summary":[]},{"type":"message","content":[part]}],
                "usage":{"input_tokens":100,"output_tokens":50}})
        }
        Vendor::Grok => {
            json!({"model":model,"choices":[{"finish_reason":"stop","message":{"content":text,
                "refusal":if refused {json!("SYNTHETIC_PRIVATE_DIAGNOSTIC")} else {Value::Null}}}],
                "usage":{"prompt_tokens":100,"completion_tokens":40,"completion_tokens_details":{"reasoning_tokens":10}}})
        }
        Vendor::Gemini => {
            json!({"modelVersion":model,"candidates":[{"finishReason":if refused {"SAFETY"} else {"STOP"},
                "content":{"parts":[{"text":"SYNTHETIC_PRIVATE_THOUGHT","thought":true},{"text":text}]}}],
                "usageMetadata":{"promptTokenCount":100,"candidatesTokenCount":40,"thoughtsTokenCount":10}})
        }
        Vendor::Anthropic => {
            let stop = if refused {
                "refusal"
            } else if mode == Mode::Distill && matches!(behavior, TRUNCATED | TRUNCATED_EARLY) {
                "max_tokens"
            } else {
                "end_turn"
            };
            let mut reply = json!({"model":model,"stop_reason":stop,
                "content":[{"type":"thinking","thinking":""},{"type":"text","text":text}]});
            if behavior != NO_USAGE {
                reply["usage"] = json!({"input_tokens":90,"cache_read_input_tokens":10,
                    "cache_creation_input_tokens":7,"cache_creation":{"ephemeral_5m_input_tokens":5,"ephemeral_1h_input_tokens":2},
                    "output_tokens":50,"extra":"SYNTHETIC_PRIVATE_USAGE"});
                if behavior == INVALID_USAGE {
                    reply["usage"]["input_tokens"] = json!(-1);
                }
            }
            reply
        }
    };
    (StatusCode::OK, Json(reply))
}
type Shared = State<Arc<FakeVendors>>;
fn router(server: Arc<FakeVendors>) -> Router {
    Router::new()
        .route(
            "/openai/v1/responses",
            post(|State(s): Shared, h: HeaderMap, Json(b): Json<Value>| async move {
                let model = b["model"].as_str().unwrap().to_owned();
                generate(Vendor::OpenAi, &s, &h, &model, b).await
            }),
        )
        .route(
            "/openai/v1/models",
            get(|State(s): Shared, h: HeaderMap| async move { list(Vendor::OpenAi, &s, &h) }),
        )
        .route(
            "/grok/v1/chat/completions",
            post(|State(s): Shared, h: HeaderMap, Json(b): Json<Value>| async move {
                let model = b["model"].as_str().unwrap().to_owned();
                generate(Vendor::Grok, &s, &h, &model, b).await
            }),
        )
        .route(
            "/grok/v1/models",
            get(|State(s): Shared, h: HeaderMap| async move { list(Vendor::Grok, &s, &h) }),
        )
        .route(
            "/gemini/v1beta/models/{call}",
            post(
                |State(s): Shared, Path(call): Path<String>, h: HeaderMap, Json(b): Json<Value>| async move {
                    let model = call.strip_suffix(":generateContent").unwrap().to_owned();
                    generate(Vendor::Gemini, &s, &h, &model, b).await
                },
            ),
        )
        .route(
            "/gemini/v1beta/models",
            get(|State(s): Shared, h: HeaderMap| async move { list(Vendor::Gemini, &s, &h) }),
        )
        .route(
            "/anthropic/v1/messages",
            post(|State(s): Shared, h: HeaderMap, Json(b): Json<Value>| async move {
                let model = b["model"].as_str().unwrap().to_owned();
                generate(Vendor::Anthropic, &s, &h, &model, b).await
            }),
        )
        .route(
            "/anthropic/v1/models",
            get(|State(s): Shared, h: HeaderMap| async move { list(Vendor::Anthropic, &s, &h) }),
        )
        .with_state(server)
}
fn path(vendor: Vendor) -> &'static str {
    match vendor {
        Vendor::OpenAi => "/openai/v1/responses",
        Vendor::Gemini => "/gemini/v1beta/models",
        Vendor::Grok => "/grok/v1/chat/completions",
        Vendor::Anthropic => "/anthropic/v1/messages",
    }
}
struct Vendors {
    f: Fixture,
    /// The four vendors' own model lists, as a composed service holds them.
    book: catalog::Book,
    server: Arc<FakeVendors>,
    vendor: Vendor,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Vendors {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Vendors {
    /// All four vendors are installed as a service composes them: each key's
    /// own list first, then the adapters that read it. `vendor`'s current
    /// model is the fixture's model.
    async fn new(vendor: Vendor) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = Arc::new(FakeVendors::default());
        let app = router(server.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let mut lists: BTreeMap<String, Arc<dyn catalog::Source>> = BTreeMap::new();
        for v in Vendor::ALL {
            let list = VendorGeneration::local_models(v, &format!("{base}{}", path(v))).unwrap();
            lists.insert(v.account().into(), Arc::new(list));
        }
        let book = catalog::Book::new(lists);
        let mut extra = BTreeMap::new();
        for v in Vendor::ALL {
            let adapter = VendorGeneration::new(v, book.clone())
                .local(&format!("{base}{}", path(v)))
                .unwrap();
            extra.insert(
                v.provider().to_owned(),
                Arc::new(adapter) as Arc<dyn adapters::Adapter>,
            );
        }
        let mut f = Fixture::with(Mode::ALL.to_vec(), extra).await;
        f.model = Model {
            provider: vendor.provider().into(),
            model: known(vendor).into(),
            model_revision: vendor.revision().into(),
            catalog_revision: super::super::vendors::CATALOG.into(),
            parameters: Default::default(),
            capability: Capability::StructuredGeneration,
            placement: Placement::SelfHosted,
            endpoint: format!("{base}{}", path(vendor)),
            region: "global".into(),
            credential: None,
            space: None,
        };
        Self {
            f,
            book,
            server,
            vendor,
            task,
        }
    }
    fn behave(&self, behavior: usize) {
        self.server.behavior.store(behavior, Ordering::SeqCst);
    }
    async fn key(&self, revision: i64, material: &str) -> Value {
        let path = format!("/settings/model-credentials/{}", self.vendor.account());
        self.f
            .ok("PUT", &path, revision, json!({"material":material}))
            .await
    }
    async fn draft(&self, surface: Surface) -> i64 {
        let path = format!("/settings/model-surfaces/{}/assignment", surface.key());
        let current: Option<i64> = sqlx::query_scalar(
            "SELECT revision FROM memory_provider_assignments WHERE binding_id=$1 AND surface=$2",
        )
        .bind(self.f.scope.binding_id)
        .bind(surface.key())
        .fetch_optional(&self.f.pool)
        .await
        .unwrap();
        let assignment = json!({"state":"model","selection":self.f.model});
        self.f
            .ok(
                "PATCH",
                &path,
                current.unwrap_or(0),
                json!({"action":"draft","assignment":assignment}),
            )
            .await["revision"]
            .as_i64()
            .unwrap()
    }
    async fn test(&self, surface: Surface, revision: i64) -> Value {
        let path = format!("/settings/model-surfaces/{}/test", surface.key());
        self.f.ok("POST", &path, revision, Value::Null).await
    }
    /// The usage receipt of a test: state, cost and recorded failure.
    async fn usage(&self, test: &Value) -> (String, Option<Value>, Option<Value>, Option<String>) {
        let id: Uuid = serde_json::from_value(test["usage_receipt"].clone()).unwrap();
        sqlx::query_as(
            "SELECT state,cost,failure,observed_model FROM memory_provider_usage WHERE id=$1",
        )
        .bind(id)
        .fetch_one(&self.f.pool)
        .await
        .unwrap()
    }
}
fn keywords(v: &Value, found: &mut Vec<String>) {
    match v {
        Value::Object(o) => {
            for (key, child) in o {
                if o.contains_key("type") {
                    found.push(key.clone());
                }
                keywords(child, found);
            }
        }
        Value::Array(a) => a.iter().for_each(|child| keywords(child, found)),
        _ => {}
    }
}

#[tokio::test]
async fn every_vendor_connects_one_account_key_and_serves_writer_and_judge() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    for vendor in Vendor::ALL {
        let mut v = Vendors::new(vendor).await;
        v.f.policies(120_000).await;
        // Connect: the vendor refuses a wrong key before anything is stored.
        let refused = v.key(0, "fixture-wrong-key").await;
        assert_eq!(refused["replaced"], false, "{vendor:?}");
        assert_eq!(refused["state"], "credentials");
        assert_eq!(refused["key_check"], "failed");
        let stored: i64 =
            sqlx::query_scalar("SELECT count(*) FROM memory_provider_account_credentials")
                .fetch_one(&v.f.pool)
                .await
                .unwrap();
        assert_eq!(stored, 0);
        // The cheap check proves a good key with no model call and no spend.
        let saved = v.key(0, KEY).await;
        assert_eq!(saved["replaced"], true, "{vendor:?}");
        assert_eq!(saved["verified"], true);
        assert_eq!(saved["key_check"], "passed");
        assert_eq!(saved["usage_receipt"], Value::Null);
        assert_eq!(saved["credential"]["provider"], vendor.account());
        assert_eq!(v.server.listings.load(Ordering::SeqCst), 2);
        assert_eq!(v.server.generations.load(Ordering::SeqCst), 0);
        assert!(!saved.to_string().contains(KEY));
        let sealed: Vec<u8> = sqlx::query_scalar(
            "SELECT sealed FROM memory_provider_account_credentials WHERE provider=$1",
        )
        .bind(vendor.account())
        .fetch_one(&v.f.pool)
        .await
        .unwrap();
        assert!(!String::from_utf8_lossy(&sealed).contains(KEY));
        sqlx::query("INSERT INTO memory_job_egress(binding_id,model_allowed,cloud_allowed) VALUES($1,true,true)")
            .bind(v.f.scope.binding_id).execute(&v.f.pool).await.unwrap();
        // Writer and Judge surfaces: draft, live test of every mode, apply.
        for surface in [
            Surface::Distill,
            Surface::UsefulnessJudge,
            Surface::DistillQualityJudge,
            Surface::PromotionAuditJudge,
        ] {
            if surface == Surface::Distill && vendor == Vendor::OpenAi {
                v.f.model
                    .parameters
                    .insert("max_tokens".into(), json!(8192));
                v.f.model
                    .parameters
                    .insert("reasoning_effort".into(), json!("low"));
            } else {
                v.f.model.parameters.clear();
            }
            let revision = v.draft(surface).await;
            let test = v.test(surface, revision).await;
            assert_eq!(test["verified"], true, "{vendor:?} {surface:?}: {test}");
            let (state, cost, failure, observed) = v.usage(&test).await;
            assert_eq!(state, "succeeded");
            // The vendor reports tokens, not money, and no price is kept.
            assert_eq!(cost, Some(json!({"source":"unknown"})));
            assert_eq!(failure, None);
            assert_eq!(observed.as_deref(), Some(v.f.model.model.as_str()));
            let path = format!("/settings/model-surfaces/{}/assignment", surface.key());
            v.f.ok("PATCH", &path, revision, json!({"action":"apply"}))
                .await;
            if surface == Surface::Distill {
                let receipt = v.f.run(Mode::Distill).await;
                assert_eq!(receipt.state, "succeeded", "{vendor:?}: {receipt:?}");
                if vendor == Vendor::OpenAi {
                    let bodies = v.server.bodies.lock().unwrap();
                    assert!(bodies.iter().any(|body| {
                        body["max_output_tokens"] == 8192 && body["reasoning"]["effort"] == "low"
                    }));
                }
                // One vendor model can serve either role, but cannot judge itself.
                let off =
                    v.f.ok(
                        "PATCH",
                        &path,
                        revision + 1,
                        json!({"action":"draft","assignment":{"state":"unconfigured"}}),
                    )
                    .await;
                let rev = off["revision"].as_i64().unwrap();
                v.test(surface, rev).await;
                v.f.ok("PATCH", &path, rev, json!({"action":"apply"})).await;
            }
        }
        let view =
            v.f.ok("GET", "/settings/model-surfaces", 0, Value::Null)
                .await;
        for mode in view["generation_modes"].as_array().unwrap() {
            if mode["surface"] == Surface::Distill.key() {
                assert_eq!(mode["retention"], Value::Null);
            } else {
                assert_eq!(mode["retention"], "provider_policy_unknown");
            }
        }
        // The same worker composition now runs a Judge job on the vendor model.
        let receipt = v.f.run(Mode::Usefulness).await;
        assert_eq!(receipt.state, "succeeded", "{vendor:?}: {receipt:?}");
        // Every request used the vendor's schema-constrained output with
        // only keywords that vendor accepts, and never another vendor.
        for body in v.server.bodies.lock().unwrap().iter() {
            let schema = match vendor {
                Vendor::OpenAi => {
                    assert_eq!(body["text"]["format"]["type"], "json_schema");
                    assert_eq!(body["text"]["format"]["strict"], true);
                    assert_eq!(body["store"], false);
                    &body["text"]["format"]["schema"]
                }
                Vendor::Grok => {
                    assert_eq!(body["response_format"]["type"], "json_schema");
                    assert_eq!(body["response_format"]["json_schema"]["strict"], true);
                    &body["response_format"]["json_schema"]["schema"]
                }
                Vendor::Gemini => {
                    assert_eq!(
                        body["generationConfig"]["responseMimeType"],
                        "application/json"
                    );
                    &body["generationConfig"]["responseJsonSchema"]
                }
                Vendor::Anthropic => {
                    assert_eq!(body["output_config"]["format"]["type"], "json_schema");
                    assert!(body.get("temperature").is_none() && body.get("fallbacks").is_none());
                    &body["output_config"]["format"]["schema"]
                }
            };
            assert_eq!(schema["type"], "object");
            assert_eq!(schema["additionalProperties"], false);
            let mut found = Vec::new();
            keywords(schema, &mut found);
            assert!(!found.iter().any(|k| k == "maxLength") || vendor == Vendor::Grok);
            if vendor == Vendor::Anthropic {
                assert!(!found
                    .iter()
                    .any(|k| matches!(k.as_str(), "maxItems" | "minimum" | "maximum")));
            }
        }
        assert_eq!(v.f.server.calls.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn anthropic_writer_tests_compact_formation_and_saves_canonical_fields() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let v = Vendors::new(Vendor::Anthropic).await;
    v.f.policies(120_000).await;
    v.key(0, KEY).await;
    let revision = v.draft(Surface::Distill).await;
    v.behave(FORMATION);
    let test = v.test(Surface::Distill, revision).await;
    assert_eq!(test["verified"], true, "{test}");
    let id: Uuid = serde_json::from_value(test["usage_receipt"].clone()).unwrap();
    let knowledge: Value = sqlx::query_scalar(
        "SELECT response#>'{output,facts,0,knowledge}' FROM memory_provider_usage WHERE id=$1",
    )
    .bind(id)
    .fetch_one(&v.f.pool)
    .await
    .unwrap();
    assert_eq!(knowledge["category"], "decision");
    assert_eq!(knowledge["state"], "accepted");
    assert!(knowledge.get("category_state").is_none());
    assert_eq!(knowledge["evidence"][0]["quote"], "Use isolated checkouts.");

    let mut wire = v.server.bodies.lock().unwrap()[0].clone();
    let choices = &wire["output_config"]["format"]["schema"]["properties"]["facts"]["items"]
        ["properties"]["knowledge"]["anyOf"];
    assert_eq!(choices.as_array().unwrap().len(), 2);
    assert_eq!(choices[1], json!({"type":"null"}));
    assert_eq!(
        choices[0]["properties"]["category_state"]["enum"],
        json!([
            "decision/accepted",
            "decision/proposed",
            "cause_effect/supported",
            "cause_effect/uncertain",
            "procedure/supported",
            "fact/supported",
            "fact/uncertain"
        ])
    );
    // Submit the legacy repeated-object shape to the same local server.
    wire["output_config"]["format"]["schema"] = schemas::schema(Mode::Distill);
    let rejected = reqwest::Client::new()
        .post(&v.f.model.endpoint)
        .header("x-api-key", KEY)
        .header("anthropic-version", "2023-06-01")
        .json(&wire)
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);

    // Even a model which ignores the enum cannot publish an illegal pair.
    // EX-270: the lesson itself is kept with its formation cleared.
    v.behave(INVALID_FORMATION);
    let invalid = v.test(Surface::Distill, revision).await;
    assert_eq!(invalid["verified"], true, "{invalid}");
    let id: Uuid = serde_json::from_value(invalid["usage_receipt"].clone()).unwrap();
    let fact: Value = sqlx::query_scalar(
        "SELECT response#>'{output,facts,0}' FROM memory_provider_usage WHERE id=$1",
    )
    .bind(id)
    .fetch_one(&v.f.pool)
    .await
    .unwrap();
    assert_eq!(fact["title"], "Checkouts");
    assert_eq!(fact["knowledge"], Value::Null);
}

/// EX-270: 174 of 177 live Writer failures in a week stopped at the output
/// ceiling. The completed facts are kept without another model call; an
/// answer cut before its first complete fact still fails.
#[tokio::test]
async fn anthropic_writer_keeps_the_facts_completed_before_the_output_ceiling() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let v = Vendors::new(Vendor::Anthropic).await;
    v.f.policies(120_000).await;
    v.key(0, KEY).await;
    let revision = v.draft(Surface::Distill).await;
    // One call per probed mode, the same as a clean answer: no retry call.
    let calls = || v.server.generations.load(Ordering::SeqCst);
    let before = calls();
    assert_eq!(v.test(Surface::Distill, revision).await["verified"], true);
    let clean = calls() - before;
    v.behave(TRUNCATED);
    let before = calls();
    let cut = v.test(Surface::Distill, revision).await;
    assert_eq!(cut["verified"], true, "{cut}");
    assert_eq!(calls() - before, clean);
    let id: Uuid = serde_json::from_value(cut["usage_receipt"].clone()).unwrap();
    let facts: Value = sqlx::query_scalar(
        "SELECT response#>'{output,facts}' FROM memory_provider_usage WHERE id=$1",
    )
    .bind(id)
    .fetch_one(&v.f.pool)
    .await
    .unwrap();
    assert_eq!(facts.as_array().unwrap().len(), 1);
    assert_eq!(facts[0]["title"], "Lesson 1");

    v.behave(TRUNCATED_EARLY);
    let early = v.test(Surface::Distill, revision).await;
    assert_eq!(early["verified"], false);
    assert_eq!(v.usage(&early).await.0, "failed");
}

#[tokio::test]
async fn anthropic_receipts_keep_reported_counts_even_when_the_answer_fails_validation() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let v = Vendors::new(Vendor::Anthropic).await;
    v.f.policies(120_000).await;
    v.key(0, KEY).await;
    let revision = v.draft(Surface::Distill).await;
    for behavior in [OK, MALFORMED, REFUSAL, OTHER_MODEL, NO_USAGE, INVALID_USAGE] {
        v.behave(behavior);
        let test = v.test(Surface::Distill, revision).await;
        assert_eq!(
            test["verified"],
            matches!(behavior, OK | NO_USAGE | INVALID_USAGE)
        );
        let id: Uuid = serde_json::from_value(test["usage_receipt"].clone()).unwrap();
        let billed: Option<Value> =
            sqlx::query_scalar("SELECT billed_tokens FROM memory_provider_usage WHERE id=$1")
                .bind(id)
                .fetch_one(&v.f.pool)
                .await
                .unwrap();
        let expected = (!matches!(behavior, NO_USAGE | INVALID_USAGE)).then(|| json!({
            "input_tokens":90,"output_tokens":50,"cache_read_input_tokens":10,"cache_creation_input_tokens":7,
            "cache_creation":{"ephemeral_5m_input_tokens":5,"ephemeral_1h_input_tokens":2}
        }));
        assert_eq!(billed, expected);
    }
}

#[tokio::test]
async fn anthropic_http_errors_keep_only_known_types_and_reason_classes() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let v = Vendors::new(Vendor::Anthropic).await;
    v.f.policies(120_000).await;
    v.key(0, KEY).await;
    let revision = v.draft(Surface::Distill).await;
    let oversized = "schema ".repeat(3_000);
    for (kind, detail, expected_kind, reason) in [
        (
            "invalid_request_error",
            "Your credit balance is too low",
            "invalid_request_error",
            "credits",
        ),
        (
            "invalid_request_error",
            "Schema is too complex for compilation",
            "invalid_request_error",
            "schema",
        ),
        (
            "not_found_error",
            "model: sample",
            "not_found_error",
            "model",
        ),
        (
            "permission_error",
            "This organization lacks permission",
            "permission_error",
            "access",
        ),
        (
            "invalid_request_error",
            "output_config.effort is unsupported",
            "invalid_request_error",
            "parameter",
        ),
        ("api_error", "unexpected error", "api_error", "other"),
        (
            "SYNTHETIC_PRIVATE_TYPE",
            "unexpected error",
            "other",
            "other",
        ),
        (
            "invalid_request_error",
            oversized.as_str(),
            "other",
            "other",
        ),
    ] {
        *v.server.anthropic_error.lock().unwrap() = Some(json!({"error":{"type":kind,
            "message":format!("{detail}: SYNTHETIC_PRIVATE_DIAGNOSTIC")}}));
        let before = v.server.generations.load(Ordering::SeqCst);
        let test = v.test(Surface::Distill, revision).await;
        assert_eq!(test["verified"], false);
        let (state, _, failure, _) = v.usage(&test).await;
        let failure = failure.unwrap();
        assert_eq!(state, "failed");
        assert_eq!(failure["api_status"], 400);
        assert_eq!(failure["api_error"], expected_kind);
        assert_eq!(failure["check"], reason);
        assert_eq!(failure["class"], "rejected");
        assert_eq!(v.server.generations.load(Ordering::SeqCst), before + 1);
        assert!(!format!("{test}{failure}").contains("SYNTHETIC_PRIVATE"));
    }
    *v.server.anthropic_error.lock().unwrap() = Some(json!("SYNTHETIC_PRIVATE_DIAGNOSTIC"));
    let test = v.test(Surface::Distill, revision).await;
    let failure = v.usage(&test).await.2.unwrap();
    assert_eq!(failure["api_error"], "other");
    assert_eq!(failure["check"], "other");
}

#[tokio::test]
async fn every_vendor_failure_is_recorded_in_the_fixed_vocabulary_and_never_retried() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    for vendor in Vendor::ALL {
        let v = Vendors::new(vendor).await;
        v.f.policies(120_000).await;
        // The provider is unreachable for the check: nothing is stored.
        v.behave(QUOTA);
        let limited = v.key(0, KEY).await;
        assert_eq!(limited["replaced"], false);
        assert_eq!(limited["state"], "quota");
        v.behave(OK);
        v.key(0, KEY).await;
        let surface = Surface::UsefulnessJudge;
        let revision = v.draft(surface).await;
        for (behavior, state, class, status) in [
            (INVALID_KEY, "credentials", "credentials", 401),
            (QUOTA, "quota", "quota", 429),
            (GATEWAY_TIMEOUT, "unavailable", "unknown", 504),
        ] {
            v.behave(behavior);
            let before = v.server.generations.load(Ordering::SeqCst);
            let test = v.test(surface, revision).await;
            assert_eq!(test["verified"], false, "{vendor:?} {behavior}");
            assert_eq!(test["state"], state, "{vendor:?} {behavior}");
            let (usage, _, failure, _) = v.usage(&test).await;
            assert_eq!(usage, "failed");
            let failure = failure.unwrap();
            assert_eq!(failure["class"], class);
            assert_eq!(failure["subtype"], "http_error");
            assert_eq!(failure["api_status"], status);
            // A sent request is never repeated, whatever the vendor said.
            assert_eq!(v.server.generations.load(Ordering::SeqCst), before + 1);
            assert!(!format!("{test}{failure}").contains("SYNTHETIC_PRIVATE"));
        }
        // A malformed answer is refused locally and its usage is still kept.
        for behavior in [MALFORMED, OTHER_MODEL] {
            v.behave(behavior);
            let test = v.test(surface, revision).await;
            assert_eq!(test["verified"], false, "{vendor:?} {behavior}");
            let (usage, cost, _, _) = v.usage(&test).await;
            assert_eq!(usage, "failed");
            assert_eq!(cost, Some(json!({"source":"unknown"})));
            assert!(!test.to_string().contains("SYNTHETIC_PRIVATE"));
        }
        v.behave(REFUSAL);
        let test = v.test(surface, revision).await;
        assert_eq!(test["verified"], false);
        assert_eq!(v.usage(&test).await.0, "failed");
        // A dated snapshot of the assigned model is the assigned model.
        v.behave(SNAPSHOT);
        let test = v.test(surface, revision).await;
        assert_eq!(test["verified"], true, "{vendor:?}: {test}");
        assert_eq!(
            v.usage(&test).await.3.as_deref(),
            Some(v.f.model.model.as_str())
        );
        // No answer within the allowed time: the outcome and cost are unknown.
        v.f.policies(1000).await;
        v.behave(SLOW);
        let before = v.server.generations.load(Ordering::SeqCst);
        let test = v.test(surface, revision).await;
        assert_eq!(test["state"], "timeout", "{vendor:?}: {test}");
        let (usage, cost, _, _) = v.usage(&test).await;
        assert_eq!(usage, "failed");
        assert_eq!(cost, Some(json!({"source":"unknown"})));
        assert_eq!(v.server.generations.load(Ordering::SeqCst), before + 1);
        // No vendor's failure reached another vendor or OpenRouter.
        assert_eq!(v.f.server.calls.load(Ordering::SeqCst), 0);
    }
}

/// EX-45: what the settings site is told about a connected vendor key.
#[tokio::test]
async fn a_key_is_offered_exactly_what_its_own_list_has_and_no_price_is_kept() {
    use memory_protocol::memory::{providers::roles::Role, settings as api};
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    for vendor in Vendor::ALL {
        let mut v = Vendors::new(vendor).await;
        v.f.policies(120_000).await;
        let service = v.f.service.clone().with_catalog(v.book.clone());
        let get = |path: String| {
            let mut request = v.f.dispatch("GET", "", 0, Value::Null);
            request.path = format!("{}{path}", api::PREFIX);
            request.idempotency_key = None;
            request.expected_revision = None;
            let service = service.clone();
            async move {
                let reply = service.dispatch(request).await;
                assert_eq!(reply.status, 200, "{}", reply.body);
                reply.body
            }
        };
        let detail = |role: Role| {
            let body = get(format!("/roles/{}", role.key()));
            async move { serde_json::from_value::<api::RoleDetail>(body.await).unwrap() }
        };
        let offered = |d: &api::RoleDetail| -> Vec<String> {
            d.choices
                .iter()
                .filter(|c| c.provider == vendor.provider())
                .map(|c| c.model.clone())
                .collect()
        };
        // No key yet: the account is listed so a key can be connected, no
        // model is shown for it and no vendor was asked.
        let accounts: api::Accounts =
            serde_json::from_value(get("/accounts".into()).await).unwrap();
        for other in Vendor::ALL {
            let account = accounts
                .accounts
                .iter()
                .find(|x| x.provider == other.account())
                .unwrap_or_else(|| panic!("{other:?} has no account card"));
            assert!(!account.connected);
        }
        assert!(offered(&detail(Role::Writer).await).is_empty());
        assert_eq!(v.server.listings.load(Ordering::SeqCst), 0);

        v.key(0, KEY).await;
        let mut listed = vec![known(vendor).to_owned(), NEW_MODEL.to_owned()];
        listed.sort_unstable();
        for role in [Role::Writer, Role::Judge] {
            let d = detail(role).await;
            // Offered: what the key's own list has, the model released today
            // included, with the vendor's name where it gives one.
            assert_eq!(offered(&d), listed, "{vendor:?} {role:?}");
            for choice in d.choices.iter().filter(|c| c.provider == vendor.provider()) {
                assert!(choice.account_connected && !choice.flat_rate);
                assert_eq!(choice.account.as_deref(), Some(vendor.account()));
                // No price is kept for a vendor model.
                assert_eq!(choice.price, None);
                assert_eq!(
                    choice
                        .name
                        .as_deref()
                        .is_some_and(|n| n.starts_with("Fixture ")),
                    matches!(vendor, Vendor::Gemini | Vendor::Anthropic)
                );
            }
            // Another vendor's models are not this key's.
            assert!(d.choices.iter().all(|c| {
                c.provider == vendor.provider()
                    || Vendor::ALL
                        .iter()
                        .all(|other| other.provider() != c.provider)
            }));
        }
        // Search and Ranking have no vendor models.
        assert!(offered(&detail(Role::Ranking).await).is_empty());

        // The model released today is drafted and passes its live test like
        // any other. Its call reserved no money and has no known cost.
        v.f.model.model = NEW_MODEL.into();
        let revision = v.draft(Surface::Distill).await;
        let test = v.test(Surface::Distill, revision).await;
        assert_eq!(test["verified"], true, "{vendor:?}: {test}");
        let id: Uuid = serde_json::from_value(test["usage_receipt"].clone()).unwrap();
        let (reserved, cost): (i64, Option<Value>) =
            sqlx::query_as("SELECT reserved_microusd,cost FROM memory_provider_usage WHERE id=$1")
                .bind(id)
                .fetch_one(&v.f.pool)
                .await
                .unwrap();
        assert_eq!(reserved, 0);
        assert_eq!(cost, Some(json!({"source":"unknown"})));
    }
}

#[test]
fn a_vendor_call_needs_no_price_and_an_applied_model_needs_no_held_list() {
    for vendor in Vendor::ALL {
        // As after a restart: no key's list has been read.
        let adapter = VendorGeneration::new(vendor, catalog::Book::new(Default::default()));
        assert!(adapter.catalog().is_empty());
        let mut m = Model {
            provider: vendor.provider().into(),
            model: "a-model-released-tomorrow".into(),
            model_revision: vendor.revision().into(),
            catalog_revision: super::super::vendors::CATALOG.into(),
            parameters: Default::default(),
            capability: Capability::StructuredGeneration,
            placement: Placement::Cloud,
            endpoint: vendor.endpoint().into(),
            region: "global".into(),
            credential: None,
            space: None,
        };
        let input = synthetic(Mode::Quality);
        // Any model of the vendor may be assigned; no price is kept for it.
        assert!(adapter.offers(&m));
        assert!(adapter.sends(&m, &input));
        // The two optional recall-time modes: bounded recall and the task-start choice.
        assert_eq!(adapter.generation_modes(&m).len(), Mode::ALL.len() + 2);
        assert_eq!(adapter.credential(&m), Some(vendor.account()));
        assert!(!adapter.flat_rate(&m));
        // The output limit is the only parameter, and it stays bounded.
        m.parameters.insert("max_tokens".into(), json!(512));
        assert!(adapter.sends(&m, &input));
        m.parameters.insert("max_tokens".into(), json!(8193));
        assert!(!adapter.sends(&m, &input));
        m.parameters.clear();
        m.parameters.insert("reasoning_effort".into(), json!("low"));
        m.parameters.insert("max_tokens".into(), json!(8192));
        let writer = synthetic(Mode::Distill);
        assert_eq!(adapter.sends(&m, &writer), vendor == Vendor::OpenAi);
        assert!(!adapter.sends(&m, &input));
        m.parameters.clear();
        m.parameters.insert("temperature".into(), json!(0));
        assert!(!adapter.offers(&m) && !adapter.sends(&m, &input));
        m.parameters.clear();
        // Another vendor's model, endpoint or contract is not this adapter's.
        for other in Vendor::ALL.into_iter().filter(|o| *o != vendor) {
            let mut wrong = m.clone();
            wrong.endpoint = other.endpoint().into();
            assert!(!adapter.offers(&wrong) && !adapter.sends(&wrong, &input));
            wrong = m.clone();
            wrong.provider = other.provider().into();
            assert!(!adapter.offers(&wrong) && !adapter.sends(&wrong, &input));
            assert!(adapter.key_check(other.account()).is_none());
        }
        assert!(adapter.key_check(vendor.account()).is_some());
        // A model ID that could not be one is refused before any request.
        for id in ["", "a/b", "../x", ".hidden", "a b", "a?b"] {
            let mut wrong = m.clone();
            wrong.model = id.into();
            assert!(!adapter.offers(&wrong), "{id}");
        }
    }
    for id in ["", "a/b", "../x", ".hidden", "a b", "a?b", &"m".repeat(129)] {
        assert!(!super::super::vendors::well_formed(id), "{id}");
    }
    assert!(super::super::vendors::well_formed("gemini-3.8-flash"));
}
