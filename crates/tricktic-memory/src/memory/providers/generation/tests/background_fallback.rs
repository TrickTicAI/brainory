//! Disposable databases and deterministic substitutes for the two subscription providers.
use super::*;
use adapters::{Adapter, CatalogEntry, Endpoint, Reply};
use fixture::Fixture;
use memory_protocol::memory::providers::roles::Role;
struct FakeSubscription {
    name: &'static str,
    behavior: AtomicUsize,
    calls: AtomicUsize,
    started: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
impl FakeSubscription {
    fn new(name: &'static str) -> Arc<Self> {
        Arc::new(Self {
            name,
            behavior: AtomicUsize::new(0),
            calls: AtomicUsize::new(0),
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        })
    }
    fn model(&self) -> Model {
        Model {
            provider: self.name.into(),
            model: format!("{}/judge", self.name),
            model_revision: "fixture-v1".into(),
            catalog_revision: "fixture-v1".into(),
            parameters: Default::default(),
            capability: Capability::StructuredGeneration,
            placement: Placement::SelfHosted,
            endpoint: if self.name == "codex-subscription" {
                "http://127.0.0.1:2/"
            } else {
                "http://127.0.0.1:1/"
            }
            .into(),
            region: "global".into(),
            credential: None,
            space: None,
        }
    }
}
#[async_trait::async_trait]
impl Adapter for FakeSubscription {
    fn catalog(&self) -> Vec<CatalogEntry> {
        let m = self.model();
        vec![CatalogEntry {
            model: m.model,
            revision: m.model_revision,
            catalog_revision: m.catalog_revision,
            capability: m.capability,
            allowed_parameters: vec![],
            endpoints: vec![Endpoint {
                url: m.endpoint,
                region: m.region,
                placement: m.placement,
            }],
        }]
    }
    fn generation_modes(&self, _: &Model) -> Vec<Mode> {
        Mode::ALL.to_vec()
    }
    fn synthetic_probe(&self, _: &Model) -> Value {
        synthetic(Mode::Quality)
    }
    fn sends(&self, m: &Model, v: &Value) -> bool {
        self.offers(m) && request(v).is_ok()
    }
    async fn call(
        &self,
        _: &Permit<'_>,
        m: &Model,
        _: Option<&Material>,
        v: &Value,
    ) -> std::result::Result<Reply, adapters::Failure> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let behavior = self.behavior.load(Ordering::SeqCst);
        if behavior == 8 {
            self.started.notify_one();
            self.release.notified().await;
        }
        match behavior {
            1 => return Err(adapters::Failure::Quota),
            2 => return Err(adapters::http_status(503)),
            3 => return Err(adapters::Failure::Unknown),
            4 => {
                return Err(adapters::reported(
                    adapters::Class::Timeout,
                    "transport_timeout",
                ))
            }
            7 => {
                return Err(adapters::reported(
                    adapters::Class::Rejected,
                    "policy_denied",
                ))
            }
            _ => {}
        }
        let value = match behavior {
            5 => json!({"output":{"results":[]}}),
            6 => json!({"disposition":"refused"}),
            _ => json!({"output":fake_output(v)}),
        };
        Ok(Reply {
            value,
            observed_model: m.model.clone(),
            billed_tokens: None,
            observed_revision: m.model_revision.clone(),
            cost: Cost::Unknown,
        })
    }
}
struct Pair {
    f: Fixture,
    claude: Arc<FakeSubscription>,
    codex: Arc<FakeSubscription>,
}
impl Pair {
    async fn new() -> Self {
        let claude = FakeSubscription::new("claude-subscription");
        let codex = FakeSubscription::new("codex-subscription");
        let mut extra: BTreeMap<String, Arc<dyn Adapter>> = BTreeMap::new();
        extra.insert(claude.name.into(), claude.clone());
        extra.insert(codex.name.into(), codex.clone());
        let f = Fixture::with(Mode::ALL.to_vec(), extra).await;
        f.configure().await;
        // Fake adapters do not open secrets, but use real account generations
        // so replacement exercises the same circuit identity as subscriptions.
        for provider in [claude.name, codex.name] {
            sqlx::query("INSERT INTO memory_provider_account_credentials(id,tenant_id,provider,sealed) VALUES($1,$2,$3,$4)").bind(Uuid::new_v4()).bind(f.scope.tenant_id).bind(provider).bind(vec![1_u8]).execute(&f.pool).await.unwrap();
        }

        sqlx::query("UPDATE memory_provider_policies SET policy=jsonb_set(policy,'{endpoints}',(policy->'endpoints')||$1::jsonb)").bind(json!([claude.model().endpoint, codex.model().endpoint])).execute(&f.pool).await.unwrap();
        for s in Role::Judge.surfaces() {
            sqlx::query("UPDATE memory_provider_assignments SET active=$3 WHERE binding_id=$1 AND surface=$2").bind(f.scope.binding_id).bind(s.key()).bind(json!({"state":"model","selection":claude.model()})).execute(&f.pool).await.unwrap();
        }
        Self { f, claude, codex }
    }
    async fn enable(&self) {
        for s in Role::Judge.surfaces() {
            sqlx::query("INSERT INTO memory_generation_backups(tenant_id,surface,enabled,primary_model,backup_model) VALUES($1,$2,true,$3,$4)").bind(self.f.scope.tenant_id).bind(s.key()).bind(json!(self.claude.model())).bind(json!(self.codex.model())).execute(&self.f.pool).await.unwrap();
        }
    }
    async fn due(&self) {
        sqlx::query("UPDATE memory_jobs SET available_at=clock_timestamp() WHERE state='queued'")
            .execute(&self.f.pool)
            .await
            .unwrap();
    }
    async fn settings(&self, method: &str, revision: i64, body: Value) -> DispatchReply {
        let mut r = self.f.dispatch(method, "", revision, body);
        r.path = format!(
            "{}/roles/judge/fallback",
            memory_protocol::memory::settings::PREFIX
        );
        self.f.service.dispatch(r).await
    }
    async fn output(&self) -> Value {
        sqlx::query_scalar("SELECT output FROM generation_fixture_commits ORDER BY id DESC LIMIT 1")
            .fetch_one(&self.f.pool)
            .await
            .unwrap()
    }
}
#[tokio::test]
async fn quota_uses_backup_once_then_elected_probe_returns_to_primary() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let p = Pair::new().await;
    p.enable().await;
    p.claude.behavior.store(1, Ordering::SeqCst);
    let first_worker = p.f.worker();
    let mut input: Request = serde_json::from_value(synthetic(Mode::PromotionAudit)).unwrap();
    input.evidence["candidates"][0]["id"] = json!("opaque-memory-7");
    let mut second = input.evidence["candidates"][0].clone();
    second["id"] = json!("opaque-memory-2");
    input.evidence["candidates"]
        .as_array_mut()
        .unwrap()
        .push(second);
    let id =
        p.f.submit(&first_worker, Mode::PromotionAudit, vec![input])
            .await;
    first_worker.run_one().await.unwrap();
    let receipt = first_worker
        .status(&p.f.scope, &p.f.fence, id)
        .await
        .unwrap();
    assert_eq!(receipt.state, "queued");
    assert_eq!(receipt.attempts, 0);
    let worker = p.f.worker();
    p.due().await;
    assert!(worker.run_one().await.unwrap());
    assert_eq!(
        worker
            .status(&p.f.scope, &p.f.fence, receipt.id)
            .await
            .unwrap()
            .state,
        "succeeded"
    );
    let out = p.output().await;
    assert_eq!(out["model"]["provider"], p.codex.name);
    assert_eq!(out["routing"]["reason"], "quota");
    assert_eq!(out["output"]["results"][0]["id"], "opaque-memory-7");
    assert_eq!(out["output"]["results"][1]["id"], "opaque-memory-2");
    assert_eq!(out["judged"], true);
    assert_eq!(p.f.committed().await, 1);
    assert_eq!(p.claude.calls.load(Ordering::SeqCst), 1);
    assert_eq!(p.codex.calls.load(Ordering::SeqCst), 1);
    assert!(!worker.run_one().await.unwrap());
    assert_eq!(p.f.committed().await, 1);
    p.claude.behavior.store(0, Ordering::SeqCst);
    sqlx::query(
        "UPDATE memory_background_accounts SET paused_until=clock_timestamp()-interval '1 second' WHERE provider=$1",
    )
    .bind(p.claude.name)
    .execute(&p.f.pool)
    .await
    .unwrap();
    assert_eq!(p.f.run(Mode::PromotionAudit).await.state, "succeeded");
    assert_eq!(p.output().await["model"]["provider"], p.claude.name);
    let clear:bool=sqlx::query_scalar("SELECT bool_and(paused_until IS NULL AND probe_until IS NULL) FROM memory_background_accounts").fetch_one(&p.f.pool).await.unwrap();
    assert!(clear);
}
#[tokio::test]
async fn outage_and_both_unavailable_retain_work_and_replacement_recovers() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let p = Pair::new().await;
    p.enable().await;
    p.claude.behavior.store(2, Ordering::SeqCst);
    p.codex.behavior.store(2, Ordering::SeqCst);
    let r = p.f.run(Mode::PromotionAudit).await;
    assert_eq!(r.reason.as_deref(), Some("provider_outage"));
    p.due().await;
    let w = p.f.worker();
    assert!(w.run_one().await.unwrap());
    p.due().await;
    assert!(!w.run_one().await.unwrap());
    assert_eq!(
        w.status(&p.f.scope, &p.f.fence, r.id).await.unwrap().state,
        "queued"
    );
    assert_eq!(p.f.committed().await, 0);
    assert_eq!(
        p.settings("GET", 0, Value::Null).await.body["configurations"][0]["state"],
        "waiting"
    );
    // A new credential generation does not inherit the old account circuit.
    sqlx::query("UPDATE memory_provider_account_credentials SET revision=revision+1,replaced_at=clock_timestamp() WHERE tenant_id=$1 AND provider=$2").bind(p.f.scope.tenant_id).bind(p.claude.name).execute(&p.f.pool).await.unwrap();
    p.claude.behavior.store(0, Ordering::SeqCst);
    p.due().await;
    assert!(w.run_one().await.unwrap());
    assert_eq!(p.f.committed().await, 1);
    assert_eq!(p.output().await["model"]["provider"], p.claude.name);
}
#[tokio::test]
async fn invalid_refused_ambiguous_and_denied_calls_never_switch_provider() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let p = Pair::new().await;
    p.enable().await;
    for behavior in [3, 4, 5, 6, 7] {
        p.claude.behavior.store(behavior, Ordering::SeqCst);
        let r = p.f.run(Mode::PromotionAudit).await;
        assert_eq!(r.state, "failed", "behavior {behavior}");
        assert_eq!(p.codex.calls.load(Ordering::SeqCst), 0);
    }
    let paused: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_background_accounts WHERE paused_until IS NOT NULL",
    )
    .fetch_one(&p.f.pool)
    .await
    .unwrap();
    assert_eq!(paused, 0);
    assert_eq!(p.f.committed().await, 0);
}
#[tokio::test]
async fn disabled_is_backward_compatible_and_owner_requires_tested_choice() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let p = Pair::new().await;
    assert_eq!(
        p.settings("GET", 0, Value::Null).await.body["configurations"],
        json!([])
    );
    let mut r = p.f.dispatch("GET", "", 0, Value::Null);
    r.path = format!("{}/roles/judge", memory_protocol::memory::settings::PREFIX);
    let role = p.f.service.dispatch(r).await;
    let choice = role.body["choices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["provider"] == p.codex.name)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(
        p.settings("PUT", 0, json!({"enabled":true,"choice":choice}))
            .await
            .status,
        200
    );
    for s in Role::Judge.surfaces() {
        let revision: i64 = sqlx::query_scalar(
            "SELECT revision FROM memory_provider_assignments WHERE binding_id=$1 AND surface=$2",
        )
        .bind(p.f.scope.binding_id)
        .bind(s.key())
        .fetch_one(&p.f.pool)
        .await
        .unwrap();
        let path = format!("/settings/model-surfaces/{}/assignment", s.key());
        let draft=p.f.ok("PATCH",&path,revision,json!({"action":"draft","assignment":{"state":"model","selection":p.codex.model()}})).await;
        let test =
            p.f.ok(
                "POST",
                &format!("/settings/model-surfaces/{}/test", s.key()),
                draft["revision"].as_i64().unwrap(),
                Value::Null,
            )
            .await;
        assert_eq!(test["verified"], true);
    }
    let enabled = p
        .settings("PUT", 0, json!({"enabled":true,"choice":choice}))
        .await;
    assert_eq!(enabled.status, 200, "{}", enabled.body);
    assert_eq!(
        p.settings("PUT", 0, json!({"enabled":false,"choice":null}))
            .await
            .status,
        409
    );
    let disabled = p
        .settings(
            "PUT",
            enabled.body["revision"].as_i64().unwrap(),
            json!({"enabled":false,"choice":null}),
        )
        .await;
    assert_eq!(disabled.status, 200);
    assert_eq!(disabled.body["configurations"][0]["state"], "disabled");
    p.claude.behavior.store(1, Ordering::SeqCst);
    let before = p.codex.calls.load(Ordering::SeqCst);
    assert_eq!(p.f.run(Mode::PromotionAudit).await.state, "queued");
    p.due().await;
    assert!(!p.f.worker().run_one().await.unwrap());
    assert_eq!(p.codex.calls.load(Ordering::SeqCst), before);
}
#[tokio::test]
async fn fallback_still_enforces_writer_independence_and_egress_policy() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let p = Pair::new().await;
    p.enable().await;
    p.claude.behavior.store(1, Ordering::SeqCst);
    assert_eq!(p.f.run(Mode::PromotionAudit).await.state, "queued");
    sqlx::query("UPDATE memory_provider_assignments SET active=$2 WHERE binding_id=$1 AND surface='memory.distill'").bind(p.f.scope.binding_id).bind(json!({"state":"model","selection":p.codex.model()})).execute(&p.f.pool).await.unwrap();
    p.due().await;
    assert!(p.f.worker().run_one().await.unwrap());
    assert_eq!(p.codex.calls.load(Ordering::SeqCst), 0);
    assert_eq!(p.f.committed().await, 0);
    let reason: String =
        sqlx::query_scalar("SELECT reason FROM memory_jobs ORDER BY created_at DESC LIMIT 1")
            .fetch_one(&p.f.pool)
            .await
            .unwrap();
    assert_eq!(reason, "judge_is_writer");
    sqlx::query("UPDATE memory_provider_assignments SET active=$2 WHERE binding_id=$1 AND surface='memory.distill'").bind(p.f.scope.binding_id).bind(json!({"state":"model","selection":p.f.model})).execute(&p.f.pool).await.unwrap();
    sqlx::query("UPDATE memory_provider_policies SET policy=jsonb_set(policy,'{endpoints}',(policy->'endpoints')-$1::text)").bind(p.codex.model().endpoint).execute(&p.f.pool).await.unwrap();
    let denied = p.f.run(Mode::PromotionAudit).await;
    assert_ne!(denied.state, "succeeded");
    assert_eq!(p.codex.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn concurrent_recovery_elects_one_primary_probe_and_routes_other_job_to_backup() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let p = Pair::new().await;
    p.enable().await;
    p.claude.behavior.store(1, Ordering::SeqCst);
    assert_eq!(p.f.run(Mode::PromotionAudit).await.state, "queued");
    sqlx::query(
        "UPDATE memory_background_accounts SET paused_until=clock_timestamp()-interval '1 second' WHERE provider=$1",
    )
    .bind(p.claude.name)
    .execute(&p.f.pool)
    .await
    .unwrap();
    p.claude.behavior.store(8, Ordering::SeqCst);
    p.due().await;
    let w = p.f.worker();
    let running = tokio::spawn(async move { w.run_one().await });
    tokio::time::timeout(Duration::from_secs(10), p.claude.started.notified())
        .await
        .unwrap();
    assert_eq!(p.f.run(Mode::PromotionAudit).await.state, "succeeded");
    assert_eq!(p.output().await["model"]["provider"], p.codex.name);
    assert_eq!(p.claude.calls.load(Ordering::SeqCst), 2);
    p.claude.release.notify_one();
    assert!(running.await.unwrap().unwrap());
    assert_eq!(p.f.committed().await, 2);
    let clear:bool=sqlx::query_scalar("SELECT paused_until IS NULL AND probe_until IS NULL FROM memory_background_accounts WHERE provider=$1").bind(p.claude.name).fetch_one(&p.f.pool).await.unwrap();
    assert!(clear);
}
#[tokio::test]
async fn backup_result_cannot_cross_a_revoked_source_fence() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let p = Pair::new().await;
    p.enable().await;
    p.claude.behavior.store(1, Ordering::SeqCst);
    assert_eq!(p.f.run(Mode::PromotionAudit).await.state, "queued");
    p.codex.behavior.store(8, Ordering::SeqCst);
    p.due().await;
    let w = p.f.worker();
    let running = tokio::spawn(async move { w.run_one().await });
    tokio::time::timeout(Duration::from_secs(10), p.codex.started.notified())
        .await
        .unwrap();
    let mut tx = p.f.pool.begin().await.unwrap();
    sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id,source_incarnation) VALUES($1,$2,$3,1,$4,$5)")
        .bind(p.f.scope.tenant_id).bind(p.f.scope.binding_id).bind(Uuid::new_v4())
        .bind(p.f.record.lineage_id).bind(p.f.source.incarnation_id).execute(&mut *tx).await.unwrap();
    sqlx::query(
        "UPDATE memory_item_sources SET payload=NULL WHERE tenant_id=$1 AND incarnation_id=$2",
    )
    .bind(p.f.scope.tenant_id)
    .bind(p.f.source.incarnation_id)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    p.codex.release.notify_one();
    running.await.unwrap().unwrap();
    assert_eq!(p.f.committed().await, 0);
}

#[tokio::test]
async fn explicit_http_outage_is_retained_without_exposing_the_upstream_body() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = Fixture::new().await;
    f.configure().await;
    f.server.behavior.store(14, Ordering::SeqCst);
    let receipt = f.run(Mode::PromotionAudit).await;
    assert_eq!(receipt.state, "queued");
    assert_eq!(receipt.reason.as_deref(), Some("provider_outage"));
    let failure: Value =
        sqlx::query_scalar("SELECT failure FROM memory_provider_usage WHERE job_id=$1")
            .bind(receipt.id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(failure["api_status"], 503);
    assert!(!failure.to_string().contains("SYNTHETIC_PRIVATE_DIAGNOSTIC"));
    assert_eq!(f.committed().await, 0);
}

mod applicability;
