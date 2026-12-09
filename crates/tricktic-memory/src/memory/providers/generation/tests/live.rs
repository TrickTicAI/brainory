//! EX-32: Writer and Judge models come from the connected account's list.
use super::*;
use crate::memory::providers::catalog::tests::{book, listed, Fixed};
use fixture::Fixture;

struct Live {
    f: Fixture,
    service: Providers,
    source: Arc<Fixed>,
    book: crate::memory::providers::catalog::Book,
}
impl Live {
    async fn new() -> Self {
        let f = Fixture::new().await;
        let source = Arc::new(Fixed::default());
        let price = Some((1000, 2000));
        *source.public.lock().unwrap() = vec![
            listed("vendor/writer", true, price),
            listed("vendor/plain", false, price),
            listed("vendor/unpriced", true, None),
            listed("vendor/elsewhere", true, price),
            listed("vendor/writer:free", true, Some((0, 0))),
        ];
        // The account does not offer every public model.
        *source.account.lock().unwrap() = vec![
            listed("vendor/writer", true, price),
            listed("vendor/plain", false, price),
            listed("vendor/unpriced", true, None),
        ];
        let book = book(source.clone());
        let adapter = Arc::new(OpenRouterLive::new(book.clone()).at(f.model.endpoint.clone()));
        let service = Providers::new(
            f.pool.clone(),
            AuthoritySelection::OwnedFixture,
            Arc::new(Custody::fixture()),
            BTreeMap::from([(
                LIVE_PROVIDER.to_owned(),
                adapter as Arc<dyn adapters::Adapter>,
            )]),
        )
        .with_catalog(book.clone());
        Self {
            f,
            service,
            source,
            book,
        }
    }
    async fn call(&self, method: &str, path: &str, revision: i64, body: Value) -> DispatchReply {
        self.service
            .dispatch(self.f.dispatch(method, path, revision, body))
            .await
    }
    async fn ok(&self, method: &str, path: &str, revision: i64, body: Value) -> Value {
        let reply = self.call(method, path, revision, body).await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        reply.body
    }
    async fn key(&self) {
        self.ok(
            "PUT",
            "/settings/model-credentials/openrouter",
            0,
            json!({"material":"fixture-only-credential"}),
        )
        .await;
    }
    fn selection(&self, model: &str) -> Value {
        json!({"state":"model","selection":Model {
            provider: LIVE_PROVIDER.into(),
            model: model.into(),
            model_revision: format!("{model}-r1"),
            catalog_revision: LIVE_CATALOG.into(),
            parameters: Default::default(),
            capability: Capability::StructuredGeneration,
            placement: Placement::SelfHosted,
            endpoint: self.f.model.endpoint.clone(),
            region: "global".into(),
            credential: None,
            space: None,
        }})
    }
    async fn draft(&self, surface: Surface, assignment: Value) -> DispatchReply {
        let revision: Option<i64> = sqlx::query_scalar(
            "SELECT revision FROM memory_provider_assignments WHERE binding_id=$1 AND surface=$2",
        )
        .bind(self.f.scope.binding_id)
        .bind(surface.key())
        .fetch_optional(&self.f.pool)
        .await
        .unwrap();
        self.call(
            "PATCH",
            &format!("/settings/model-surfaces/{}/assignment", surface.key()),
            revision.unwrap_or(0),
            json!({"action":"draft","assignment":assignment}),
        )
        .await
    }
    async fn test(&self, surface: Surface, revision: i64) -> Value {
        self.ok(
            "POST",
            &format!("/settings/model-surfaces/{}/test", surface.key()),
            revision,
            Value::Null,
        )
        .await
    }
}

#[tokio::test]
async fn choices_are_the_models_the_connected_account_offers_with_structured_output_priced_or_not()
{
    let l = Live::new().await;
    let catalogs = l
        .ok("GET", "/settings/model-catalogs", 0, Value::Null)
        .await;
    let c = &catalogs["catalogs"][0];
    assert_eq!(c["provider"], LIVE_PROVIDER);
    assert_eq!(c["account"], "openrouter");
    assert_eq!(c["state"], "no_account_key");
    assert_eq!(c["entries"], json!([]));
    assert_eq!(l.source.account_fetches.load(Ordering::SeqCst), 0);

    l.key().await;
    let catalogs = l
        .ok("GET", "/settings/model-catalogs", 0, Value::Null)
        .await;
    let c = &catalogs["catalogs"][0];
    assert_eq!(c["source"], "account");
    assert_eq!(c["state"], "listed");
    assert!(c["listed_at"].is_string());
    let entries = c["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2, "{entries:?}");
    // A model the account lists without a price is offered like any other.
    assert_eq!(entries[0]["model"], "vendor/unpriced");
    assert_eq!(entries[0]["name"], "Fixture vendor/unpriced");
    assert_eq!(entries[0]["billing"], "metered");
    assert_eq!(entries[0]["price"], Value::Null);
    assert_eq!(entries[1]["model"], "vendor/writer");
    assert_eq!(entries[1]["revision"], "vendor/writer-r1");
    assert_eq!(entries[1]["catalog_revision"], LIVE_CATALOG);
    assert_eq!(entries[1]["name"], "Fixture vendor/writer");
    assert_eq!(entries[1]["billing"], "metered");
    assert_eq!(
        entries[1]["price"],
        json!({"input_microusd_per_million_tokens":1000,"output_microusd_per_million_tokens":2000})
    );
    // Cached briefly: a second read does not ask the provider again.
    l.ok("GET", "/settings/model-catalogs", 0, Value::Null)
        .await;
    assert_eq!(l.source.account_fetches.load(Ordering::SeqCst), 1);

    // The provider goes away: a refresh says so and keeps the last list.
    l.source.fail.store(true, Ordering::SeqCst);
    let refreshed = l
        .ok("POST", "/settings/model-catalogs/refresh", 0, Value::Null)
        .await;
    assert_eq!(
        refreshed["refreshed"],
        json!([{"provider":LIVE_PROVIDER,"state":"stale","models":2}])
    );
    let catalogs = l
        .ok("GET", "/settings/model-catalogs", 0, Value::Null)
        .await;
    assert_eq!(catalogs["catalogs"][0]["state"], "stale");
    assert!(catalogs["catalogs"][0]["message"]
        .as_str()
        .unwrap()
        .contains("could not be fetched"));
    // A refused key is its own state.
    l.source.refuse.store(true, Ordering::SeqCst);
    let refreshed = l
        .ok("POST", "/settings/model-catalogs/refresh", 0, Value::Null)
        .await;
    assert_eq!(refreshed["refreshed"][0]["state"], "credentials");
    assert_eq!(refreshed["refreshed"][0]["models"], 0);
}

#[tokio::test]
async fn any_listed_model_serves_either_role_after_every_mode_passes_priced_or_not() {
    let l = Live::new().await;
    l.f.policies(120_000).await;
    l.key().await;
    // The Judge runs a model listed with a price, the Writer one listed
    // without: both are tested, applied and called the same way.
    for (surface, model) in [
        (Surface::PromotionAuditJudge, "vendor/writer"),
        (Surface::Distill, "vendor/unpriced"),
    ] {
        let before = l.f.server.calls.load(Ordering::SeqCst);
        let draft = l.draft(surface, l.selection(model)).await;
        assert_eq!(draft.status, 200, "{}", draft.body);
        let revision = draft.body["revision"].as_i64().unwrap();
        // Apply is refused until the live test has passed.
        assert_eq!(
            l.call(
                "PATCH",
                &format!("/settings/model-surfaces/{}/assignment", surface.key()),
                revision,
                json!({"action":"apply"})
            )
            .await
            .status,
            409
        );
        let tested = l.test(surface, revision).await;
        assert_eq!(tested["verified"], true, "{tested}");
        let modes: Vec<Mode> = Mode::ALL
            .into_iter()
            .filter(|m| m.surface() == surface)
            .collect();
        assert_eq!(tested["mode_checks"].as_array().unwrap().len(), modes.len());
        assert_eq!(
            l.f.server.calls.load(Ordering::SeqCst) - before,
            modes.len()
        );
        l.ok(
            "PATCH",
            &format!("/settings/model-surfaces/{}/assignment", surface.key()),
            revision,
            json!({"action":"apply"}),
        )
        .await;
        if surface == Surface::PromotionAuditJudge {
            // Exercise the same model in either role, never both at once.
            let path = format!("/settings/model-surfaces/{}/assignment", surface.key());
            let off = l
                .ok(
                    "PATCH",
                    &path,
                    revision + 1,
                    json!({"action":"draft","assignment":{"state":"unconfigured"}}),
                )
                .await;
            let rev = off["revision"].as_i64().unwrap();
            l.test(surface, rev).await;
            l.ok("PATCH", &path, rev, json!({"action":"apply"})).await;
        }
    }
    // Every request names its model, pins no upstream provider and carries
    // no highest price, listed or not (ADR 0005).
    let bodies = l.f.server.bodies.lock().await.clone();
    for model in ["vendor/writer", "vendor/unpriced"] {
        assert!(bodies.iter().any(|body| body["model"] == model), "{model}");
    }
    for body in &bodies {
        assert_eq!(
            body["provider"],
            json!({"allow_fallbacks":false,"require_parameters":true,"data_collection":"deny"})
        );
        assert_eq!(body["response_format"]["json_schema"]["strict"], true);
    }
    // No call reserved money, whatever the policies' stored hourly ceiling.
    let reserved: Vec<i64> = sqlx::query_scalar(
        "SELECT reserved_microusd FROM memory_provider_usage WHERE binding_id=$1",
    )
    .bind(l.f.scope.binding_id)
    .fetch_all(&l.f.pool)
    .await
    .unwrap();
    assert!(!reserved.is_empty() && reserved.iter().all(|v| *v == 0));
    let surfaces = l
        .ok("GET", "/settings/model-surfaces", 0, Value::Null)
        .await;
    let state = |surfaces: &Value, key: &str| {
        surfaces["surfaces"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["surface"] == key)
            .unwrap()["state"]
            .clone()
    };
    assert_eq!(state(&surfaces, "memory.distill"), "ready");

    // A price appearing or changing keeps the model running; a model the
    // provider moved to another revision needs a new test and stops until then.
    *l.source.public.lock().unwrap() = vec![listed("vendor/unpriced", true, Some((5000, 9000)))];
    assert!(l.book.refresh().await);
    let surfaces = l
        .ok("GET", "/settings/model-surfaces", 0, Value::Null)
        .await;
    assert_eq!(state(&surfaces, "memory.distill"), "ready");
    let mut moved = listed("vendor/unpriced", true, Some((5000, 9000)));
    moved.revision = "vendor/unpriced-r2".into();
    *l.source.public.lock().unwrap() = vec![moved];
    assert!(l.book.refresh().await);
    let surfaces = l
        .ok("GET", "/settings/model-surfaces", 0, Value::Null)
        .await;
    assert_eq!(state(&surfaces, "memory.distill"), "unavailable");
}

#[tokio::test]
async fn unlisted_unstructured_and_substituted_models_are_refused() {
    let l = Live::new().await;
    l.f.policies(120_000).await;
    l.key().await;
    for model in ["vendor/plain", "vendor/writer:free", "vendor/never-listed"] {
        let reply = l.draft(Surface::Distill, l.selection(model)).await;
        assert_eq!(reply.status, 503, "{model}: {}", reply.body);
        assert_eq!(reply.body["code"], "unavailable");
    }
    let mut stale = l.selection("vendor/writer");
    stale["selection"]["model_revision"] = json!("vendor/writer-r0");
    assert_eq!(l.draft(Surface::Distill, stale).await.status, 503);
    let mut reviewed = l.selection("vendor/writer");
    reviewed["selection"]["catalog_revision"] = json!("fixture-c1");
    assert_eq!(l.draft(Surface::Distill, reviewed).await.status, 503);
    assert_eq!(l.f.server.calls.load(Ordering::SeqCst), 0);

    // The provider may answer under the listed dated slug, never another model.
    let draft = l
        .draft(Surface::Distill, l.selection("vendor/writer"))
        .await;
    let revision = draft.body["revision"].as_i64().unwrap();
    l.f.server.behavior.store(13, Ordering::SeqCst);
    assert_eq!(l.test(Surface::Distill, revision).await["verified"], true);
    let draft = l
        .draft(Surface::Distill, l.selection("vendor/writer"))
        .await;
    let revision = draft.body["revision"].as_i64().unwrap();
    l.f.server.behavior.store(6, Ordering::SeqCst);
    let tested = l.test(Surface::Distill, revision).await;
    assert_eq!(tested["verified"], false);
    assert_eq!(
        l.call(
            "PATCH",
            "/settings/model-surfaces/memory.distill/assignment",
            revision,
            json!({"action":"apply"})
        )
        .await
        .status,
        409
    );
    // Malformed output fails the same strict local validation as any model.
    let draft = l
        .draft(Surface::Distill, l.selection("vendor/writer"))
        .await;
    let revision = draft.body["revision"].as_i64().unwrap();
    l.f.server.behavior.store(2, Ordering::SeqCst);
    assert_eq!(l.test(Surface::Distill, revision).await["verified"], false);

    // The provider stops listing a price for the model: it is called all
    // the same.
    let calls = l.f.server.calls.load(Ordering::SeqCst);
    let draft = l
        .draft(Surface::Distill, l.selection("vendor/writer"))
        .await;
    let revision = draft.body["revision"].as_i64().unwrap();
    *l.source.public.lock().unwrap() = vec![listed("vendor/writer", true, None)];
    assert!(l.book.refresh().await);
    l.f.server.behavior.store(0, Ordering::SeqCst);
    assert_eq!(l.test(Surface::Distill, revision).await["verified"], true);
    assert!(l.f.server.calls.load(Ordering::SeqCst) > calls);
}
