use super::*;
use crate::memory::jobs::startup::learning_registry;
use fixture::Fixture;

#[tokio::test]
async fn standalone_registry_runs_real_entity_handler_and_reports_only_registered_modes() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = Fixture::new().await;
    f.configure().await;
    let mut providers = f.service.clone();
    let mut adapters = (*providers.adapters).clone();
    // Only its catalog is needed here; no judge subprocess or paid call occurs.
    let judge_adapter = ClaudeSubscription::new(
        "/unused-fixture-claude".into(),
        "/unused-fixture-scratch".into(),
    )
    .unwrap();
    adapters.insert(subscription::PROVIDER.into(), Arc::new(judge_adapter));
    providers.adapters = Arc::new(adapters);
    let (registry, providers) =
        learning_registry(f.pool.clone(), AuthoritySelection::OwnedFixture, providers).unwrap();
    assert_eq!(
        registry.available(),
        vec![
            "memory.agent_write_judge",
            "memory.auto_promotion_audit",
            "memory.consolidate",
            "memory.entities",
            "memory.reflect",
            "memory.usefulness_judge",
        ]
    );
    assert_eq!(providers.generation_workers.len(), 6);
    assert!(registry.sources.contains_key("candidates"));
    let worker = jobs::Worker::new(f.pool.clone(), AuthoritySelection::OwnedFixture, registry);
    let id = worker
        .submit(Submission {
            version: VERSION,
            kind: "memory.entities".into(),
            reference: f.reference(),
            idempotency_key: Uuid::new_v4(),
            payload: Value::Null,
        })
        .await
        .unwrap()
        .id;
    let before = f.server.calls.load(Ordering::SeqCst);
    assert!(worker.run_one().await.unwrap());
    let receipt = worker.status(&f.scope, &f.fence, id).await.unwrap();
    assert_eq!(receipt.state, "succeeded", "{receipt:?}");
    assert_eq!(f.server.calls.load(Ordering::SeqCst), before + 1);
    assert_eq!(f.committed().await, 0); // Real graph handler, not fixture commit.
}

#[tokio::test]
async fn worker_rejects_untrusted_references_before_egress() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = Fixture::new().await;
    f.configure().await;
    let port = f.service.worker_generation(Surface::Distill).unwrap();
    let mut other = f.reference();
    other.scope.binding_id = Uuid::new_v4();
    let before = f.server.calls.load(Ordering::SeqCst);
    assert!(port
        .call(
            &Permit {
                reference: &other,
                effect_id: Uuid::new_v4(),
                internal: true
            },
            Surface::Distill.key(),
            &synthetic(Mode::Distill)
        )
        .await
        .is_err());
    // A valid assignment never bypasses the worker permit.
    sqlx::query("UPDATE memory_provider_assignments SET active_revision=active_revision+1,active=jsonb_set(active,'{selection,parameters}', '{\"temperature\":0.25}'::jsonb) WHERE binding_id=$1 AND surface=$2")
        .bind(f.scope.binding_id).bind(Surface::Distill.key()).execute(&f.pool).await.unwrap();
    assert!(port
        .call(
            &Permit {
                reference: &f.reference(),
                effect_id: Uuid::new_v4(),
                internal: true
            },
            Surface::Distill.key(),
            &synthetic(Mode::Distill)
        )
        .await
        .is_err());
    assert_eq!(f.server.calls.load(Ordering::SeqCst), before);
}

async fn apply_model(
    f: &Fixture,
    surface: Surface,
    model: Model,
) -> memory_protocol::memory::DispatchReply {
    let path = format!("/settings/model-surfaces/{}/assignment", surface.key());
    let revision: i64 = sqlx::query_scalar(
        "SELECT revision FROM memory_provider_assignments WHERE binding_id=$1 AND surface=$2",
    )
    .bind(f.scope.binding_id)
    .bind(surface.key())
    .fetch_one(&f.pool)
    .await
    .unwrap();
    let draft = f
        .ok(
            "PATCH",
            &path,
            revision,
            json!({"action":"draft","assignment":{"state":"model","selection":model}}),
        )
        .await;
    let revision = draft["revision"].as_i64().unwrap();
    let tested = f
        .ok(
            "POST",
            &format!("/settings/model-surfaces/{}/test", surface.key()),
            revision,
            Value::Null,
        )
        .await;
    assert_eq!(tested["verified"], true);
    f.call("PATCH", &path, revision, json!({"action":"apply"}))
        .await
}

#[tokio::test]
async fn one_worker_follows_new_writer_and_judge_and_records_admitted_identity() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = Fixture::new().await;
    f.configure().await;
    let worker = f.worker();
    for (mode, original) in [
        (Mode::Distill, "fixture/structured"),
        (Mode::Usefulness, "fixture/judge"),
    ] {
        let input: Request = serde_json::from_value(synthetic(mode)).unwrap();
        let first = f.submit(&worker, mode, vec![input.clone()]).await;
        assert!(worker.run_one().await.unwrap());
        assert_eq!(
            worker
                .status(&f.scope, &f.fence, first)
                .await
                .unwrap()
                .state,
            "succeeded"
        );
        let old: Value = sqlx::query_scalar(
            "SELECT output FROM generation_fixture_commits ORDER BY id DESC LIMIT 1",
        )
        .fetch_one(&f.pool)
        .await
        .unwrap();
        assert_eq!(old["model"]["model"], original);
        let mut alternate = f.model.clone();
        alternate.model = "fixture/alternate".into();
        // Submit before apply: even an already queued job resolves at execution.
        let next = f.submit(&worker, mode, vec![input]).await;
        assert_eq!(
            apply_model(&f, mode.surface(), alternate.clone())
                .await
                .status,
            200
        );
        assert!(worker.run_one().await.unwrap());
        assert_eq!(
            worker.status(&f.scope, &f.fence, next).await.unwrap().state,
            "succeeded"
        );
        let latest: Value = sqlx::query_scalar(
            "SELECT output FROM generation_fixture_commits ORDER BY id DESC LIMIT 1",
        )
        .fetch_one(&f.pool)
        .await
        .unwrap();
        assert_eq!(latest["model"], identity(&alternate));
        // Restore Writer before assigning the same alternative to Judge.
        if mode == Mode::Distill {
            assert_eq!(
                apply_model(&f, Surface::Distill, f.model.clone())
                    .await
                    .status,
                200
            );
        }
    }
}

#[tokio::test]
async fn applying_either_role_as_the_other_is_refused_and_legacy_invalid_jobs_fail_without_calls() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = Fixture::new().await;
    f.configure().await;
    for surface in [
        Surface::UsefulnessJudge,
        Surface::DistillQualityJudge,
        Surface::PromotionAuditJudge,
    ] {
        let refusal = apply_model(&f, surface, f.model.clone()).await;
        assert_eq!(refusal.status, 409);
        assert_eq!(refusal.body["code"], "judge_is_writer");
        assert!(refusal.body["message"]
            .as_str()
            .unwrap()
            .contains("different model"));
    }
    let mut judge = f.model.clone();
    judge.model = "fixture/judge".into();
    assert_eq!(
        apply_model(&f, Surface::Distill, judge).await.body["code"],
        "judge_is_writer"
    );
    // Reproduce the old persisted shape without using the now-guarded apply API.
    sqlx::query("UPDATE memory_provider_assignments SET active=(SELECT active FROM memory_provider_assignments WHERE binding_id=$1 AND surface='memory.distill') WHERE binding_id=$1 AND surface='memory.usefulness_judge'")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    let calls = f.server.calls.load(Ordering::SeqCst);
    let receipt = f.run(Mode::Usefulness).await;
    assert_eq!(receipt.state, "failed");
    assert_eq!(receipt.reason.as_deref(), Some("judge_is_writer"));
    assert_eq!(f.server.calls.load(Ordering::SeqCst), calls);
    assert_eq!(f.committed().await, 0);
}

#[tokio::test]
async fn old_cached_reply_recovers_identity_from_the_admitted_call_without_rewriting_history() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = Fixture::new().await;
    f.configure().await;
    let mut reference = f.reference();
    reference.purpose = Purpose::Setup;
    reference.sources.clear();
    let permit = Permit {
        reference: &reference,
        effect_id: Uuid::new_v4(),
        internal: true,
    };
    let revision: i64 = sqlx::query_scalar("SELECT active_revision FROM memory_provider_assignments WHERE binding_id=$1 AND surface='memory.distill'")
        .bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
    let input = synthetic(Mode::Distill);
    let reply = f
        .service
        .invoke(&permit, Surface::Distill, revision, false, false, &input)
        .await
        .unwrap();
    assert_eq!(reply["model"], identity(&f.model));
    // The exact current stored reply shape, before EX-41 enriched responses.
    sqlx::query(
        "UPDATE memory_provider_usage SET response=response-'model'-'producer' WHERE id=$1",
    )
    .bind(permit.effect_id)
    .execute(&f.pool)
    .await
    .unwrap();
    let before: Value =
        sqlx::query_scalar("SELECT to_jsonb(u) FROM memory_provider_usage u WHERE id=$1")
            .bind(permit.effect_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let calls = f.server.calls.load(Ordering::SeqCst);
    let cached = f
        .service
        .invoke(&permit, Surface::Distill, revision, false, false, &input)
        .await
        .unwrap();
    assert_eq!(cached["model"], identity(&f.model));
    assert_eq!(f.server.calls.load(Ordering::SeqCst), calls);
    let after: Value =
        sqlx::query_scalar("SELECT to_jsonb(u) FROM memory_provider_usage u WHERE id=$1")
            .bind(permit.effect_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(before, after);
}
