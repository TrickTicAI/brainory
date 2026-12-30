//! Composition qualification uses private synthetic files and zero egress.
use super::*;
use std::os::unix::fs::PermissionsExt;

struct ProfileRoot(std::path::PathBuf);
impl Drop for ProfileRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn profile() -> (ProfileRoot, std::path::PathBuf) {
    profile_with_rates(time::OffsetDateTime::now_utc() + time::Duration::hours(1))
}
/// The private host file as installed before EX-32: hand-entered rates with
/// an expiry for both subscription models and both OpenRouter models.
fn profile_with_rates(expiry: time::OffsetDateTime) -> (ProfileRoot, std::path::PathBuf) {
    let root = ProfileRoot(std::env::temp_dir().join(format!("memory-runtime-{}", Uuid::new_v4())));
    std::fs::create_dir(&root.0).unwrap();
    std::fs::set_permissions(&root.0, std::fs::Permissions::from_mode(0o700)).unwrap();
    let key = root.0.join("fixture-key");
    std::fs::write(&key, [9u8; 32]).unwrap();
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    let model = |id| {
        json!({"provider":"claude-subscription","model":id,
        "model_revision":"claude-cli.2.1.289.contract.v1","catalog_revision":"tricktic.claude-subscription.2026-10-05.v1",
        "parameters":{},"capability":"structured_generation","placement":"cloud",
        "endpoint":"https://api.anthropic.com/v1/messages","region":"provider-global","credential":null,"space":null})
    };
    let expiry = expiry
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let rate = json!({"model_revision":"claude-cli.2.1.289.contract.v1","input_microusd_per_million_tokens":1,
        "output_microusd_per_million_tokens":1,"expires_at":expiry});
    let value = json!({"contract":"tricktic.memory.subscription-worker.v1","custody_key":key,
        "claude_executable":"/unused-fixture-claude","scratch_directory":root.0,
        "learning":{"producer":model("claude-haiku-4-5-20251001"),"judge":model("claude-sonnet-5-5")},
        "rates":{"claude-haiku-4-5-20251001":rate,"claude-sonnet-5-5":rate},
        "openrouter":{"embedding":{"model_revision":"voyage-4-large.openrouter-contract.v1","microusd_per_million_tokens":1,"expires_at":expiry},
            "rerank":{"model_revision":"rerank-3.openrouter-contract.v1","microusd_per_million_tokens":1,"expires_at":expiry}}});
    let path = root.0.join("profile.json");
    std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    (root, path)
}

#[tokio::test]
async fn standalone_profile_connects_exact_catalogs_and_reindex_without_activation_or_spending() {
    let (a, mut scope, fence, ade, agent) = tests::fixture().await;
    scope.capabilities.push("memory.manage_models".into());
    scope.read_only = false;
    scope.grant_revision = sqlx::query_scalar("UPDATE memory_facade_grants SET capabilities=$3,read_only=false,revision=revision+1 WHERE binding_id=$1 AND actor_id=$2 RETURNING revision")
        .bind(scope.binding_id).bind(scope.actor_id).bind(&scope.capabilities).fetch_one(&a.pool).await.unwrap();
    let (_root, path) = profile();
    let (registry, _) =
        super::super::jobs::startup::configured_registry(a.pool.clone(), &path).unwrap();
    assert_eq!(registry.available().len(), 7);
    assert!(registry.available().contains(&"memory.reindex"));
    assert!(registry.available().contains(&"memory.agent_write_judge"));
    let mut r = Dispatch {
        contract_version: ADAPTER_VERSION.into(),
        request_id: Uuid::new_v4(),
        scope,
        fence,
        method: "GET".into(),
        path: "/api/v1/settings/model-catalogs".into(),
        query: None,
        body: Value::Null,
        idempotency_key: None,
        expected_revision: None,
        stream_cursor: None,
    };
    assert_eq!(
        tests::request(&a, "/api/v1/memory/ade/dispatch", &ade, json!(r))
            .await
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    let a = a.with_fixture_profile(&path).unwrap();
    assert!(a
        .context
        .same_context(a.providers.as_ref().unwrap().context()));
    assert_eq!(
        tests::request(&a, "/api/v1/memory/ade/dispatch", &agent, json!(r))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let reply = tests::request(&a, "/api/v1/memory/ade/dispatch", &ade, json!(r)).await;
    assert_eq!(reply.status(), StatusCode::OK);
    let reply: Value = serde_json::from_slice(
        &axum::body::to_bytes(reply.into_body(), 65536)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(reply["status"], 200);
    let catalogs = reply["body"]["catalogs"].as_array().unwrap();
    // The profile's four catalogs, four default vendors (EX-45), and
    // default managed Codex (EX-73), without executable configuration.
    assert_eq!(catalogs.len(), 9);
    for (provider, account) in [
        ("openai-generation", "openai"),
        ("gemini-generation", "gemini"),
        ("grok-generation", "grok"),
        ("anthropic-generation", "anthropic"),
    ] {
        assert!(
            catalogs.iter().any(|v| v["provider"] == provider
                && v["account"] == account
                && v["source"] == "account"
                && v["state"] == "no_account_key"
                && v["entries"] == json!([])),
            "{provider}"
        );
    }
    // Writer and Judge models on OpenRouter come from the account's own list;
    // nothing is offered before an account key is connected.
    assert!(catalogs
        .iter()
        .any(|v| v["provider"] == "openrouter-generation"
            && v["source"] == "account"
            && v["state"] == "no_account_key"
            && v["entries"] == json!([])));
    assert!(catalogs
        .iter()
        .any(|v| v["provider"] == "claude-subscription"
            && v["source"] == "release"
            && v["entries"][0]["billing"] == "subscription"));
    assert!(catalogs
        .iter()
        .any(|v| v["provider"] == "codex-subscription"
            && v["source"] == "account"
            && v["state"] == "no_account_key"
            && v["entries"] == json!([])));
    assert!(catalogs.iter().any(|v| v["provider"] == "openrouter-voyage"
        && v["entries"][0]["calibration"]["threshold"].is_number()));
    assert!(catalogs.iter().any(|v| v["provider"] == "openrouter-voyage"
        && v["entries"][0]["model"] == "voyageai/voyage-4-large"));
    assert!(catalogs
        .iter()
        .any(|v| v["provider"] == "openrouter-voyage-rerank"
            && v["entries"][0]["model"] == "voyageai/rerank-3"));
    let caps = a
        .capabilities(r.scope.clone(), r.fence.clone())
        .await
        .unwrap();
    assert!(caps.controls_version.is_none());
    assert!(!caps.inventory_complete);
    assert!(caps.coverage.is_empty());
    r.method = "PATCH".into();
    r.path = "/api/v1/settings/model-surfaces/memory.embedding/assignment".into();
    r.idempotency_key = Some("fixture-setting".into());
    r.expected_revision = Some("0".into());
    r.body = json!({});
    let reply = tests::request(&a, "/api/v1/memory/ade/dispatch", &ade, json!(r)).await;
    assert_eq!(reply.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(reply.into_body(), 65536)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(body["code"], "coverage_incomplete");
    for table in [
        "memory_provider_assignments",
        "memory_provider_credentials",
        "memory_provider_usage",
        "memory_jobs",
    ] {
        // Other tests share this disposable database, but every fixture owns
        // a distinct binding. Check only this composition's durable state.
        let count: i64 =
            sqlx::query_scalar(&format!("SELECT count(*) FROM {table} WHERE binding_id=$1"))
                .bind(r.scope.binding_id)
                .fetch_one(&a.pool)
                .await
                .unwrap();
        assert_eq!(count, 0, "composition must not create durable state");
    }
}

async fn manage(a: &Authority, scope: &mut Scope) {
    scope.capabilities.push("memory.manage_models".into());
    scope.read_only = false;
    scope.grant_revision = sqlx::query_scalar("UPDATE memory_facade_grants SET capabilities=$3,read_only=false,revision=revision+1 WHERE binding_id=$1 AND actor_id=$2 RETURNING revision")
        .bind(scope.binding_id).bind(scope.actor_id).bind(&scope.capabilities).fetch_one(&a.pool).await.unwrap();
}
fn management(scope: &Scope, fence: &Fence, method: &str, path: &str, body: Value) -> Dispatch {
    Dispatch {
        contract_version: ADAPTER_VERSION.into(),
        request_id: Uuid::new_v4(),
        scope: scope.clone(),
        fence: fence.clone(),
        method: method.into(),
        path: path.into(),
        query: None,
        body,
        idempotency_key: (method != "GET").then(|| Uuid::new_v4().to_string()),
        expected_revision: (method != "GET").then(|| "0".into()),
        stream_cursor: None,
    }
}
/// EX-32 R-5: an installation from before this release, with its private
/// profile's rates long expired, upgrades without touching the file or the
/// database, and every live model, embedding space, history row and key keeps
/// working.
#[tokio::test]
async fn an_installation_from_before_the_live_catalog_keeps_working_after_upgrade() {
    use crate::memory::providers::{embeddings, generation, rerank};
    use memory_protocol::memory::providers::{Capability, Model, Placement, Surface};
    let (a, mut scope, fence, _, _) = tests::fixture().await;
    manage(&a, &mut scope).await;
    let (_root, path) =
        profile_with_rates(time::OffsetDateTime::now_utc() - time::Duration::days(1));
    // Before EX-32 an expired rate refused the whole composition at startup.
    let (registry, _) =
        super::super::jobs::startup::configured_registry(a.pool.clone(), &path).unwrap();
    assert_eq!(registry.available().len(), 7);
    let a = a.with_fixture_profile(&path).unwrap();
    let providers = a.providers.clone().unwrap();

    // The current shape: policies, one sealed key per provider, applied models
    // with their catalog identities, their history and a ready embedding space.
    let policy = json!({"cloud_allowed":true,"endpoints":[embeddings::OPENROUTER_ENDPOINT,rerank::OPENROUTER_ENDPOINT,"https://api.anthropic.com/v1/messages"],
        "regions":["provider-global"],"sensitivities":["normal"],"diagnostic_body_capture":false,
        "limits":{"requests_per_hour":1000,"concurrency":4,"spend_microusd_per_hour":100_000,"max_attempts":2,"timeout_ms":120_000}});
    for id in [scope.tenant_id, scope.binding_id] {
        sqlx::query(
            "INSERT INTO memory_provider_policies(tenant_id,scope_id,policy) VALUES($1,$2,$3)",
        )
        .bind(scope.tenant_id)
        .bind(id)
        .bind(&policy)
        .execute(&a.pool)
        .await
        .unwrap();
    }
    for provider in ["openrouter", "claude-subscription"] {
        let reply = providers
            .dispatch(management(
                &scope,
                &fence,
                "PUT",
                &format!("/api/memory/v1/settings/model-credentials/{provider}"),
                json!({"material":"sk-ant-oat01-fixture-only-credential"}),
            ))
            .await;
        assert_eq!(reply.status, 200, "{}", reply.body);
    }
    let subscription = |model: &str| Model {
        provider: "claude-subscription".into(),
        model: model.into(),
        model_revision: "claude-cli.2.1.289.contract.v1".into(),
        catalog_revision: "tricktic.claude-subscription.2026-10-05.v1".into(),
        parameters: Default::default(),
        capability: Capability::StructuredGeneration,
        placement: Placement::Cloud,
        endpoint: "https://api.anthropic.com/v1/messages".into(),
        region: "provider-global".into(),
        credential: None,
        space: None,
    };
    let mut search = Model {
        provider: embeddings::OPENROUTER_VOYAGE.into(),
        model: embeddings::OPENROUTER_VOYAGE_MODEL.into(),
        model_revision: "voyage-4-large.openrouter-contract.v1".into(),
        catalog_revision: embeddings::CATALOG.into(),
        parameters: [("dimensions".to_owned(), json!(1024))]
            .into_iter()
            .collect(),
        capability: Capability::Embedding,
        placement: Placement::Cloud,
        endpoint: embeddings::OPENROUTER_ENDPOINT.into(),
        region: embeddings::REGION.into(),
        credential: None,
        space: None,
    };
    search.space = Some(embeddings::space::identity(&search).unwrap());
    let ranking = Model {
        provider: rerank::OPENROUTER_PROVIDER.into(),
        model: rerank::OPENROUTER_MODEL.into(),
        model_revision: rerank::OPENROUTER_REVISION.into(),
        catalog_revision: rerank::CATALOG.into(),
        parameters: Default::default(),
        capability: Capability::Rerank,
        placement: Placement::Cloud,
        endpoint: rerank::OPENROUTER_ENDPOINT.into(),
        region: rerank::REGION.into(),
        credential: None,
        space: None,
    };
    let applied = [
        (Surface::Embedding, search.clone()),
        (Surface::Rerank, ranking),
        (Surface::Distill, subscription("claude-haiku-4-5-20251001")),
        (
            Surface::DistillQualityJudge,
            subscription("claude-sonnet-5-5"),
        ),
        (Surface::UsefulnessJudge, subscription("claude-sonnet-5-5")),
        (
            Surface::PromotionAuditJudge,
            subscription("claude-sonnet-5-5"),
        ),
    ];
    for (surface, model) in &applied {
        let active = json!({"state":"model","selection":model});
        sqlx::query("INSERT INTO memory_provider_assignments(binding_id,surface,revision,active_revision,active,health,checked_at,active_health,active_checked_at) VALUES($1,$2,2,2,$3,'ready',clock_timestamp(),'ready',clock_timestamp())")
            .bind(scope.binding_id).bind(surface.key()).bind(&active).execute(&a.pool).await.unwrap();
        sqlx::query("INSERT INTO memory_provider_history(binding_id,surface,revision,active) VALUES($1,$2,2,$3)")
            .bind(scope.binding_id).bind(surface.key()).bind(&active).execute(&a.pool).await.unwrap();
    }
    let space = embeddings::space::validate(&search, 2).unwrap();
    let space_id = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_embedding_spaces(id,binding_id,assignment_revision,assignment,model_space,state) VALUES($1,$2,2,$3,$4,'ready')")
        .bind(space_id).bind(scope.binding_id).bind(json!(search)).bind(json!(space)).execute(&a.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_embedding_reads(binding_id,space_id,revision) VALUES($1,$2,1)")
        .bind(scope.binding_id)
        .bind(space_id)
        .execute(&a.pool)
        .await
        .unwrap();
    let before: Vec<Value> = sqlx::query_scalar("SELECT to_jsonb(t) FROM (SELECT 'assignment' AS kind,surface,revision,active_revision,active,active_health FROM memory_provider_assignments WHERE binding_id=$1 UNION ALL SELECT 'history',surface,revision,revision,active,'' FROM memory_provider_history WHERE binding_id=$1 ORDER BY 1,2) t")
        .bind(scope.binding_id).fetch_all(&a.pool).await.unwrap();

    let get = |path: &'static str| {
        let (providers, scope, fence) = (providers.clone(), scope.clone(), fence.clone());
        async move {
            let reply = providers
                .dispatch(management(&scope, &fence, "GET", path, Value::Null))
                .await;
            assert_eq!(reply.status, 200, "{}", reply.body);
            reply.body
        }
    };
    // Every applied model is still served by an installed adapter, has a
    // current key and needs no new test.
    let surfaces = get("/api/v1/settings/model-surfaces").await;
    for (surface, _) in &applied {
        let s = surfaces["surfaces"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["surface"] == surface.key())
            .unwrap();
        assert_eq!(s["state"], "ready", "{s}");
        assert_eq!(s["active_revision"], 2);
    }
    for mode in surfaces["generation_modes"].as_array().unwrap() {
        if mode["mode"] == "usefulness" {
            assert_eq!(mode["required"], false);
            assert_eq!(mode["state"], "switched_off");
        } else {
            assert_eq!(mode["state"], "ready", "{mode}");
        }
    }
    let history = get("/api/v1/settings/model-assignments/history").await;
    assert_eq!(history["items"].as_array().unwrap().len(), applied.len());
    let keys = get("/api/memory/v1/settings/model-credentials").await;
    assert_eq!(keys.to_string().matches("\"revoked\":false").count(), 2);
    // The read space still resolves its model and keeps its own cutoffs.
    providers
        .bind_model(&scope, &fence, Surface::Embedding)
        .await
        .unwrap();
    assert_eq!(
        crate::memory::retrieval::rank::space_calibration(Some(&space.model)),
        crate::memory::retrieval::rank::VOYAGE_4_LARGE_SPACE_CALIBRATION
    );
    // Worker ports are role-based; legacy selections are resolved at dispatch.
    for (surface, _) in &applied[2..] {
        providers.worker_generation(*surface).unwrap();
    }
    assert_eq!(generation::SUBSCRIPTION_PROVIDER, "claude-subscription");
    // Reading settings after the upgrade rewrote nothing.
    let after: Vec<Value> = sqlx::query_scalar("SELECT to_jsonb(t) FROM (SELECT 'assignment' AS kind,surface,revision,active_revision,active,active_health FROM memory_provider_assignments WHERE binding_id=$1 UNION ALL SELECT 'history',surface,revision,revision,active,'' FROM memory_provider_history WHERE binding_id=$1 ORDER BY 1,2) t")
        .bind(scope.binding_id).fetch_all(&a.pool).await.unwrap();
    assert_eq!(before, after);
}
/// EX-32 R-4: Search and Ranking accept only models the release was
/// calibrated for. Other adapters and models in the code base stay unselectable.
#[tokio::test]
async fn an_uncalibrated_search_or_ranking_model_cannot_be_selected() {
    use crate::memory::providers::{embeddings, rerank};
    let (a, mut scope, fence, _, _) = tests::fixture().await;
    manage(&a, &mut scope).await;
    let (_root, path) = profile();
    let a = a.with_fixture_profile(&path).unwrap();
    let providers = a.providers.clone().unwrap();
    let draft = |surface: &'static str, selection: Value| {
        let (providers, scope, fence) = (providers.clone(), scope.clone(), fence.clone());
        async move {
            providers
                .dispatch(management(
                    &scope,
                    &fence,
                    "PATCH",
                    &format!("/api/v1/settings/model-surfaces/{surface}/assignment"),
                    json!({"action":"draft","assignment":{"state":"model","selection":selection}}),
                ))
                .await
        }
    };
    let mut search = json!({"provider":embeddings::OPENROUTER_VOYAGE,"model":embeddings::OPENROUTER_VOYAGE_MODEL,
        "model_revision":"voyage-4-large.openrouter-contract.v1","catalog_revision":embeddings::CATALOG,
        "parameters":{"dimensions":1024},"capability":"embedding","placement":"cloud",
        "endpoint":embeddings::OPENROUTER_ENDPOINT,"region":embeddings::REGION,"credential":null,"space":null});
    search["space"] = json!(embeddings::space::identity(
        &serde_json::from_value(search.clone()).unwrap()
    )
    .unwrap());
    let ranking = json!({"provider":rerank::OPENROUTER_PROVIDER,"model":rerank::OPENROUTER_MODEL,
        "model_revision":rerank::OPENROUTER_REVISION,"catalog_revision":rerank::CATALOG,
        "parameters":{},"capability":"rerank","placement":"cloud",
        "endpoint":rerank::OPENROUTER_ENDPOINT,"region":rerank::REGION,"credential":null,"space":null});
    for (surface, uncalibrated) in [
        ("memory.embedding", {
            let mut m = search.clone();
            m["model"] = json!("voyageai/voyage-4");
            m
        }),
        ("memory.embedding", {
            let mut m = search.clone();
            m["provider"] = json!(embeddings::VOYAGE);
            m
        }),
        ("memory.rerank", {
            let mut m = ranking.clone();
            m["model"] = json!("voyageai/rerank-2.5");
            m
        }),
        ("memory.rerank", {
            let mut m = ranking.clone();
            m["model_revision"] = json!("rerank-3.other-contract.v1");
            m
        }),
        ("memory.rerank", {
            // One model's name never carries the other's revision (EX-310).
            let mut m = ranking.clone();
            m["model"] = json!(rerank::OPENROUTER_LITE_MODEL);
            m
        }),
    ] {
        let reply = draft(surface, uncalibrated).await;
        assert_eq!(reply.status, 503, "{}", reply.body);
        assert_eq!(reply.body["code"], "unavailable");
    }
    for (surface, calibrated) in [("memory.embedding", search), ("memory.rerank", ranking)] {
        let reply = draft(surface, calibrated).await;
        assert_eq!(reply.status, 200, "{}", reply.body);
    }
}

/// EX-31: the account-level settings API answers through the service with
/// the release's real catalogs, in role terms, without any provider call.
#[tokio::test]
async fn account_settings_list_the_release_models_for_each_role_through_the_service() {
    use memory_protocol::memory::{providers::roles::Role, settings as api};
    let (a, mut scope, fence, ade, agent) = tests::fixture().await;
    scope.capabilities.push("memory.manage_models".into());
    scope.read_only = false;
    scope.grant_revision = sqlx::query_scalar("UPDATE memory_facade_grants SET capabilities=$3,read_only=false,revision=revision+1 WHERE binding_id=$1 AND actor_id=$2 RETURNING revision")
        .bind(scope.binding_id).bind(scope.actor_id).bind(&scope.capabilities).fetch_one(&a.pool).await.unwrap();
    let (_root, path) = profile();
    let a = a.with_fixture_profile(&path).unwrap();
    let get = |path: String| Dispatch {
        contract_version: ADAPTER_VERSION.into(),
        request_id: Uuid::new_v4(),
        scope: scope.clone(),
        fence: fence.clone(),
        method: "GET".into(),
        path: format!("{}{path}", api::PREFIX),
        query: None,
        body: Value::Null,
        idempotency_key: None,
        expected_revision: None,
        stream_cursor: None,
    };
    let body = |reply: Response| async move {
        assert_eq!(reply.status(), StatusCode::OK);
        let reply: Value = serde_json::from_slice(
            &axum::body::to_bytes(reply.into_body(), 1 << 20)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(reply["status"], 200, "{reply}");
        reply["body"].clone()
    };
    // An agent credential never reaches the account settings.
    let refused = tests::request(
        &a,
        "/api/v1/memory/ade/dispatch",
        &agent,
        json!(get("/overview".into())),
    )
    .await;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);

    let reply = tests::request(
        &a,
        "/api/v1/memory/ade/dispatch",
        &ade,
        json!(get("/overview".into())),
    )
    .await;
    let overview: api::Overview = serde_json::from_value(body(reply).await).unwrap();
    assert_eq!(overview.contract, api::CONTRACT);
    assert_eq!(
        overview.roles.iter().map(|r| r.role).collect::<Vec<_>>(),
        Role::ALL
    );
    assert!(overview
        .roles
        .iter()
        .all(|r| r.state == api::RoleState::Off && r.model.is_none()));
    let accounts: Vec<&str> = overview
        .accounts
        .iter()
        .map(|x| x.provider.as_str())
        .collect();
    // The profile names no vendor: the service installs the four itself
    // (EX-45), each waiting for a key. Their models are whatever that key
    // lists, so none is offered below before one is connected.
    assert_eq!(
        accounts,
        [
            "claude-subscription",
            "openrouter",
            "anthropic",
            "codex-subscription",
            "gemini",
            "grok",
            "openai"
        ]
    );
    assert!(overview.accounts.iter().all(|x| !x.connected));
    assert_eq!(overview.index.state, api::IndexState::Idle);
    assert_eq!(overview.worker.models, api::Switch::Off);

    // Search/Ranking and Claude retain their existing composition. Codex
    // choices come only from a connected account, never a release allowlist.
    let subscription = [
        "claude-haiku-4-5-20251001",
        "claude-haiku-5-5",
        "claude-sonnet-5-5",
        "claude-opus-5-5",
    ];
    for (role, models, account) in [
        (Role::Search, &["voyageai/voyage-4-large"][..], "openrouter"),
        (
            Role::Ranking,
            &["voyageai/rerank-3", "voyageai/rerank-3-lite"][..],
            "openrouter",
        ),
        (Role::Writer, &subscription[..], "claude-subscription"),
        (Role::Judge, &subscription[..], "claude-subscription"),
    ] {
        let reply = tests::request(
            &a,
            "/api/v1/memory/ade/dispatch",
            &ade,
            json!(get(format!("/roles/{}", role.key()))),
        )
        .await;
        let detail: api::RoleDetail = serde_json::from_value(body(reply).await).unwrap();
        let mut offered: Vec<&str> = detail.choices.iter().map(|c| c.model.as_str()).collect();
        let mut expected = models.to_vec();
        offered.sort_unstable();
        expected.sort_unstable();
        assert_eq!(offered, expected, "{role:?}: {:?}", detail.choices);
        for choice in &detail.choices {
            let expected_account = if choice.model.starts_with("gpt-") {
                "codex-subscription"
            } else {
                account
            };
            assert_eq!(choice.account.as_deref(), Some(expected_account));
            assert!(!choice.account_connected && !choice.current);
            assert_eq!(
                choice.flat_rate,
                expected_account.ends_with("-subscription")
            );
        }
    }
    // Reading settings stores nothing.
    for table in [
        "memory_provider_assignments",
        "memory_account_settings_history",
    ] {
        let count: i64 =
            sqlx::query_scalar(&format!("SELECT count(*) FROM {table} WHERE binding_id=$1"))
                .bind(scope.binding_id)
                .fetch_one(&a.pool)
                .await
                .unwrap();
        assert_eq!(count, 0);
    }
}

#[tokio::test]
async fn owner_limit_upgrade_is_reachable_through_authenticated_service() {
    let (a, mut scope, fence, ade, agent) = tests::fixture().await;
    manage(&a, &mut scope).await;
    scope.scope_type = "global_user".into();
    scope.repository_id = None;
    sqlx::query(
        "UPDATE memory_facade_bindings SET scope_type='global_user',repository_id=NULL WHERE id=$1",
    )
    .bind(scope.binding_id)
    .execute(&a.pool)
    .await
    .unwrap();
    let (_root, path) = profile();
    // Exercise the serving router on invented rows in the disposable database.
    // Fixture mode intentionally refuses management mutations.
    sqlx::query("UPDATE memory_item_store_state SET fixture_only=false WHERE binding_id=$1")
        .bind(scope.binding_id)
        .execute(&a.pool)
        .await
        .unwrap();
    let a = Authority::with_context(crate::memory::runtime_authority::RuntimeAuthority::serving(
        a.pool.clone(),
    ))
    .with_fixture_profile(&path)
    .unwrap();
    let r = management(
        &scope,
        &fence,
        "POST",
        "/api/memory/v1/settings/account/limits/upgrade",
        json!({}),
    );
    let refused = tests::request(&a, "/api/v1/memory/ade/dispatch", &agent, json!(r)).await;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    let reply = tests::request(&a, "/api/v1/memory/ade/dispatch", &ade, json!(r)).await;
    let status = reply.status();
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(reply.into_body(), 1 << 20)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], 200, "{body}");
    assert_eq!(body["body"]["changed"], 0);
    assert_eq!(body["body"]["concurrency"], 32);
}
