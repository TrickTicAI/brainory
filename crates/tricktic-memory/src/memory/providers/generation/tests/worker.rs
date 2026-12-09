use super::*;
use fixture::Fixture;
pub(super) struct Invoke {
    providers: Providers,
    graph_receipt: bool,
}
#[async_trait::async_trait]
impl Handler for Invoke {
    async fn execute(
        &self,
        ctx: &jobs::Context,
        payload: &Value,
    ) -> std::result::Result<Step, Failure> {
        let inputs = payload["requests"].as_array().ok_or(Failure::Permanent)?;
        let input = inputs
            .get(ctx.checkpoint() as usize)
            .ok_or(Failure::Permanent)?;
        let r = request(input).map_err(|_| Failure::Permanent)?;
        // This generic fixture bypasses the real entity handler. Honor its
        // pre-egress receipt contract using the same admitted source loader.
        if r.mode == Mode::Entities && self.graph_receipt {
            let reference = ctx.reference();
            let mut access = self
                .providers
                .store
                .access(&reference.scope, &reference.fence, "remember", false)
                .await
                .map_err(|_| Failure::Cancelled)?;
            let evidence = crate::memory::graph::load(&mut access.tx, reference)
                .await
                .map_err(|_| Failure::Cancelled)?;
            let lineages = evidence
                .iter()
                .flat_map(|e| {
                    e.record
                        .lineage_parents
                        .iter()
                        .copied()
                        .chain([e.reference.lineage])
                })
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            let incarnations = evidence
                .iter()
                .flat_map(|e| e.incarnations.iter().copied())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            sqlx::query("INSERT INTO memory_graph_enrichment(job_id,tenant_id,binding_id,actor_id,lineages,incarnations,sensitivities) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(job_id) DO NOTHING")
                .bind(ctx.job_id()).bind(reference.scope.tenant_id).bind(reference.scope.binding_id)
                .bind(reference.scope.actor_id).bind(lineages).bind(incarnations)
                .bind(evidence.iter().map(|e|e.record.sensitivity.clone()).collect::<Vec<_>>())
                .execute(&mut *access.tx).await.map_err(|_| Failure::Permanent)?;
            access.commit().await.map_err(|_| Failure::Cancelled)?;
        }
        let model = self
            .providers
            .worker_generation(r.mode.surface())
            .map_err(|_| Failure::Unavailable)?;
        let result = ctx
            .model(model.as_ref(), r.mode.surface().key(), input)
            .await?;
        Ok(Step {
            done: ctx.checkpoint() as usize + 1 == inputs.len(),
            result,
        })
    }
    async fn commit(
        &self,
        tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
        r: &Reference,
        result: &Value,
    ) -> jobs::Result<()> {
        sqlx::query("INSERT INTO generation_fixture_commits(binding_id,output) VALUES($1,$2)")
            .bind(r.scope.binding_id)
            .bind(result)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }
}
impl Fixture {
    pub fn registry(&self, missing: Option<Mode>) -> jobs::registry::Registry {
        let mut registry = jobs::registry::Registry::default();
        for kind in [
            "memory.consolidate",
            "memory.reflect",
            "memory.entities",
            "memory.usefulness_judge",
            "memory.auto_promotion_audit",
        ] {
            if missing.is_some_and(|m| readiness::job(m) == kind) {
                continue;
            }
            registry
                .register(
                    Descriptor {
                        kind,
                        capability: "remember",
                        purpose: PurposeClass::Learning,
                    },
                    Arc::new(Invoke {
                        providers: self.service.clone(),
                        graph_receipt: true,
                    }),
                )
                .unwrap();
        }
        registry
    }
    pub fn worker(&self) -> jobs::Worker {
        jobs::Worker::new(
            self.pool.clone(),
            AuthoritySelection::OwnedFixture,
            self.registry(None),
        )
    }
    pub async fn submit(&self, worker: &jobs::Worker, mode: Mode, inputs: Vec<Request>) -> Uuid {
        worker
            .submit(Submission {
                version: VERSION,
                kind: readiness::job(mode).into(),
                reference: self.reference(),
                idempotency_key: Uuid::new_v4(),
                payload: json!({"requests":inputs}),
            })
            .await
            .unwrap()
            .id
    }
    pub async fn run(&self, mode: Mode) -> memory_protocol::memory::jobs::Receipt {
        self.run_with_worker(&self.worker(), mode).await
    }
    async fn run_with_worker(
        &self,
        worker: &jobs::Worker,
        mode: Mode,
    ) -> memory_protocol::memory::jobs::Receipt {
        let input: Request = serde_json::from_value(synthetic(mode)).unwrap();
        let id = self.submit(worker, mode, vec![input]).await;
        worker.run_one().await.unwrap();
        worker.status(&self.scope, &self.fence, id).await.unwrap()
    }
    pub async fn committed(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM generation_fixture_commits")
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}
#[tokio::test]
async fn entity_provider_dispatch_without_dependency_receipt_is_denied() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = Fixture::new().await;
    f.configure().await;
    let mut registry = jobs::registry::Registry::default();
    registry
        .register(
            Descriptor {
                kind: "memory.entities",
                capability: "remember",
                purpose: PurposeClass::Learning,
            },
            Arc::new(Invoke {
                providers: f.service.clone(),
                graph_receipt: false,
            }),
        )
        .unwrap();
    let worker = jobs::Worker::new(f.pool.clone(), AuthoritySelection::OwnedFixture, registry);
    let id = f
        .submit(
            &worker,
            Mode::Entities,
            vec![serde_json::from_value(synthetic(Mode::Entities)).unwrap()],
        )
        .await;
    let before = f.server.calls.load(Ordering::SeqCst);
    worker.run_one().await.unwrap();
    let receipt = worker.status(&f.scope, &f.fence, id).await.unwrap();
    assert_eq!(receipt.state, "failed");
    assert_eq!(receipt.reason.as_deref(), Some("unavailable"));
    assert_eq!(f.server.calls.load(Ordering::SeqCst), before);
    assert_eq!(f.committed().await, 0);
}
#[tokio::test]
async fn every_mode_runs_real_worker_registry_http_and_guarded_commit() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = Fixture::new().await;
    f.configure().await;
    let handle = f
        .service
        .bind_generation(&f.scope, &f.fence, Mode::Distill)
        .await
        .unwrap();
    let mut other = f.reference();
    other.scope.binding_id = Uuid::new_v4();
    let before = f.server.calls.load(Ordering::SeqCst);
    assert!(matches!(
        handle
            .call(
                &Permit {
                    reference: &other,
                    effect_id: Uuid::new_v4(),
                    internal: true
                },
                Mode::Distill.surface().key(),
                &synthetic(Mode::Distill)
            )
            .await,
        Err(Failure::Permanent)
    ));
    assert_eq!(f.server.calls.load(Ordering::SeqCst), before);
    for mode in Mode::ALL {
        let receipt = f.run(mode).await;
        assert_eq!(receipt.state, "succeeded", "{mode:?}: {receipt:?}");
    }
    assert_eq!(f.committed().await, 8);
    assert_eq!(f.server.calls.load(Ordering::SeqCst), 16);
    let bodies = f.server.bodies.lock().await;
    for body in bodies.iter() {
        assert_eq!(body["provider"]["allow_fallbacks"], false);
        assert_eq!(body["provider"]["require_parameters"], true);
        assert_eq!(body["provider"]["data_collection"], "deny");
        assert_eq!(body["provider"]["only"], json!(["fixture-provider"]));
        assert!(body.get("tools").is_none());
        assert_eq!(body["response_format"]["json_schema"]["strict"], true);
    }
    let (learning,setup):(i64,i64)=sqlx::query_as("SELECT count(*) FILTER(WHERE purpose='learning'),count(*) FILTER(WHERE purpose='setup') FROM memory_provider_usage").fetch_one(&f.pool).await.unwrap();
    assert_eq!((learning, setup), (8, 8));
    let judgments: Vec<Value> =
        sqlx::query_scalar("SELECT output FROM generation_fixture_commits ORDER BY id")
            .fetch_all(&f.pool)
            .await
            .unwrap();
    assert_eq!(judgments[0]["output"], json!({"facts":[]}));
    assert_eq!(judgments[3]["output"]["verdict"], "unknown");
}
#[tokio::test]
async fn audit_batches_have_independent_effects_timeouts_and_prompt() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = Fixture::new().await;
    f.configure().await;
    let worker = f.worker();
    let evidence = json!({"candidates":(0..30).map(|i|json!({"id":format!("candidate-{i}"),"content":"Synthetic durable fact"})).collect::<Vec<_>>(),"counterexamples":[]});
    let inputs = batches(Mode::PromotionAudit, evidence).unwrap();
    assert_eq!(inputs.len(), 3);
    let id = f.submit(&worker, Mode::PromotionAudit, inputs).await;
    for _ in 0..3 {
        assert!(worker.run_one().await.unwrap());
    }
    let receipt = worker.status(&f.scope, &f.fence, id).await.unwrap();
    assert_eq!(receipt.state, "succeeded");
    assert_eq!(receipt.checkpoint, 3);
    let effects: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT effect_id) FROM memory_job_effects WHERE job_id=$1",
    )
    .bind(id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(effects, 3);
    let windows:Vec<f64>=sqlx::query_scalar("SELECT extract(epoch FROM expires_at-created_at)::float8 FROM memory_provider_usage WHERE purpose='learning'").fetch_all(&f.pool).await.unwrap();
    assert!(windows.iter().all(|n| *n >= 120.0));
    let bodies = f.server.bodies.lock().await;
    for body in bodies.iter().rev().take(3) {
        assert!(body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("Independently audit"));
    }
    assert_ne!(
        prompts::prompt(Mode::Quality),
        prompts::prompt(Mode::PromotionAudit)
    );
}
#[tokio::test]
async fn long_generation_call_survives_old_http_and_context_deadlines() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = Fixture::new().await;
    f.configure().await;
    f.server.behavior.store(12, Ordering::SeqCst);
    assert_eq!(f.run(Mode::PromotionAudit).await.state, "succeeded");
    assert_eq!(f.committed().await, 1);
}
#[tokio::test]
async fn only_confirmed_unsent_attempts_retry_and_failure_never_becomes_abstention() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = Fixture::new().await;
    f.configure().await;
    // This fault matrix deliberately runs many modes in one synthetic hour.
    // Isolate failure classification from the separately tested volume limit.
    sqlx::query("UPDATE memory_usefulness_limits SET requests_per_hour=100,requests_per_day=100")
        .execute(&f.pool)
        .await
        .unwrap();
    let worker = f.worker().with_lease(Duration::from_secs(3600));
    f.adapter.unsent.store(1, Ordering::SeqCst);
    let before = f.adapter.attempts.load(Ordering::SeqCst);
    assert_eq!(
        f.run_with_worker(&worker, Mode::Distill).await.state,
        "succeeded"
    );
    assert_eq!(f.adapter.attempts.load(Ordering::SeqCst) - before, 2);
    // The confirmed-unsent case above needs the retry timer. The immediate
    // replies below exercise output classification. Keep periodic cancellation
    // checks from racing their database transactions on a delayed runner.
    let _clock = crate::memory::retrieval::timing::test_clock::pause().await;
    for behavior in [2, 3, 6, 7, 8, 9, 10, 11] {
        f.server.behavior.store(behavior, Ordering::SeqCst);
        for mode in Mode::ALL {
            if behavior == 7
                && !matches!(
                    mode,
                    Mode::Quality
                        | Mode::ReflectionQuality
                        | Mode::Correction
                        | Mode::PromotionAudit
                )
            {
                continue;
            }
            let before = f.adapter.attempts.load(Ordering::SeqCst);
            let calls = f.server.calls.load(Ordering::SeqCst);
            let receipt = f.run_with_worker(&worker, mode).await;
            if receipt.state != "failed" {
                let lease_active: Option<bool> = sqlx::query_scalar(
                    "SELECT lease_until > clock_timestamp() FROM memory_jobs WHERE id=$1",
                )
                .bind(receipt.id)
                .fetch_one(&f.pool)
                .await
                .unwrap();
                let usage: Vec<String> =
                    sqlx::query_scalar("SELECT state FROM memory_provider_usage WHERE job_id=$1")
                        .bind(receipt.id)
                        .fetch_all(&f.pool)
                        .await
                        .unwrap();
                panic!("{mode:?}/{behavior}: {receipt:?}, lease_active={lease_active:?}, usage={usage:?}, adapter attempts={}, HTTP calls={}, fixture commits={}",
                    f.adapter.attempts.load(Ordering::SeqCst) - before,
                    f.server.calls.load(Ordering::SeqCst) - calls,
                    f.committed().await);
            }
            if matches!(behavior, 3 | 11) {
                assert_eq!(receipt.reason.as_deref(), Some("refused"));
            }
            if matches!(behavior, 8..=10) {
                assert_eq!(receipt.reason.as_deref(), Some("invalid_output"));
                let cost: Value =
                    sqlx::query_scalar("SELECT cost FROM memory_provider_usage WHERE job_id=$1")
                        .bind(receipt.id)
                        .fetch_one(&f.pool)
                        .await
                        .unwrap();
                assert_eq!(cost["source"], "observed");
            }
            assert_eq!(f.adapter.attempts.load(Ordering::SeqCst) - before, 1);
        }
    }
    tokio::time::resume();
    assert_eq!(f.committed().await, 1);
    let export = f
        .service
        .export_page(&f.scope, &f.fence, None)
        .await
        .unwrap();
    assert!(!export.to_string().contains("SYNTHETIC_PRIVATE_DIAGNOSTIC"));
}
#[tokio::test]
async fn learning_grant_can_resolve_models_without_settings_management_permission() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let mut f = Fixture::new().await;
    f.configure().await;
    f.scope.capabilities.retain(|c| c != "memory.manage_models");
    f.scope.grant_revision = sqlx::query_scalar("UPDATE memory_facade_grants SET capabilities=$3,revision=revision+1 WHERE binding_id=$1 AND actor_id=$2 RETURNING revision")
        .bind(f.scope.binding_id).bind(f.scope.actor_id).bind(&f.scope.capabilities).fetch_one(&f.pool).await.unwrap();
    assert_eq!(f.run(Mode::Distill).await.state, "succeeded");
}
#[tokio::test]
async fn fenced_outputs_are_validated_and_authorized_fallback_is_unjudged() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = Fixture::new().await;
    f.configure().await;
    f.server.behavior.store(1, Ordering::SeqCst);
    for mode in Mode::ALL {
        assert_eq!(f.run(mode).await.state, "succeeded");
    }
    f.server.behavior.store(2, Ordering::SeqCst);
    let mut input: Request = serde_json::from_value(synthetic(Mode::PromotionAudit)).unwrap();
    input.fallback = Fallback::Heuristic;
    let worker = f.worker();
    let id = f.submit(&worker, Mode::PromotionAudit, vec![input]).await;
    worker.run_one().await.unwrap();
    assert_eq!(
        worker.status(&f.scope, &f.fence, id).await.unwrap().state,
        "succeeded"
    );
    let result: Value = sqlx::query_scalar(
        "SELECT output FROM generation_fixture_commits ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(result["judged"], false);
    assert_eq!(result["output"]["results"][0]["approved"], false);
    assert_eq!(result["failure"], "invalid_output");
}

#[tokio::test]
async fn background_account_limit_is_shared_by_every_generation_surface() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = Fixture::new().await;
    f.configure().await;
    let worker = f.worker();
    let mut ids = Vec::new();
    for mode in [
        Mode::Distill,
        Mode::Quality,
        Mode::Usefulness,
        Mode::Correction,
        Mode::PromotionAudit,
        Mode::Reflection,
    ] {
        ids.push(
            f.submit(
                &worker,
                mode,
                vec![serde_json::from_value(synthetic(mode)).unwrap()],
            )
            .await,
        );
    }
    let before = f.server.calls.load(Ordering::SeqCst);
    f.server.behavior.store(5, Ordering::SeqCst);
    assert!(worker.run_one().await.unwrap());
    let held: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_jobs WHERE state='queued' AND memory_background_limited(binding_id,kind,checkpoint,id)")
        .fetch_one(&f.pool).await.unwrap();
    assert_eq!(
        held,
        ids.len() as i64,
        "every configured generation surface must see the account pause"
    );
    // Workers must not make further transport calls during the account pause.
    for _ in 0..ids.len() {
        if !worker.run_one().await.unwrap() {
            break;
        }
    }
    let pauses: Vec<(String,i64,bool,Vec<String>)> = sqlx::query_as("SELECT provider,credential_revision,coalesce(paused_until>clock_timestamp(),false),adapters FROM memory_background_accounts")
        .fetch_all(&f.pool).await.unwrap();
    assert_eq!(
        f.server.calls.load(Ordering::SeqCst),
        before + 1,
        "{pauses:?}"
    );
    assert_eq!(pauses.iter().filter(|p| p.2).count(), 1, "{pauses:?}");
    for id in &ids {
        let receipt = worker.status(&f.scope, &f.fence, *id).await.unwrap();
        assert_eq!(receipt.state, "queued", "{receipt:?}");
        assert_eq!(receipt.attempts, 0);
    }
    // A restart sees the durable pause, without another transport call.
    let restarted = f.worker();
    for _ in 0..ids.len() {
        if !restarted.run_one().await.unwrap() {
            break;
        }
    }
    assert_eq!(f.server.calls.load(Ordering::SeqCst), before + 1);
    f.server.behavior.store(0, Ordering::SeqCst);
    sqlx::query(
        "UPDATE memory_background_accounts SET paused_until=clock_timestamp()-interval '1 second'",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE memory_jobs SET available_at=clock_timestamp() WHERE state='queued'")
        .execute(&f.pool)
        .await
        .unwrap();
    for _ in 0..ids.len() {
        assert!(restarted.run_one().await.unwrap());
    }
    for id in ids {
        assert_eq!(
            restarted
                .status(&f.scope, &f.fence, id)
                .await
                .unwrap()
                .state,
            "succeeded"
        );
    }
    assert_eq!(f.committed().await, 6);
    assert_eq!(f.server.calls.load(Ordering::SeqCst), before + 7);
}
