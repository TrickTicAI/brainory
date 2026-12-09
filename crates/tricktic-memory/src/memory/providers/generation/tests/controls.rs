use super::*;
use fixture::Fixture;
#[tokio::test]
async fn setup_exposes_every_mode_and_missing_worker_without_fabricating_readiness() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let mut f = Fixture::new().await;
    f.configure().await;
    f.service = f
        .service
        .clone()
        .with_generation_workers(&f.registry(Some(Mode::Entities)));
    let body = f
        .ok("GET", "/settings/model-surfaces", 0, Value::Null)
        .await;
    let modes = body["generation_modes"].as_array().unwrap();
    assert_eq!(modes.len(), Mode::ALL.len());
    for mode in modes {
        assert_eq!(mode["required"], true);
        assert_eq!(
            mode["state"],
            if mode["mode"] == "entities" {
                "worker_unavailable"
            } else {
                "ready"
            }
        );
        assert_eq!(mode["retention"], "collection_denied");
    }
    assert_eq!(body["diagnostic_body_capture"], false);
    f.policies(1000).await;
    let body = f
        .ok("GET", "/settings/model-surfaces", 0, Value::Null)
        .await;
    assert_eq!(body["generation_modes"][7]["state"], "timeout_policy");
    let receipt = f.run(Mode::PromotionAudit).await;
    assert_eq!(receipt.state, "cancelled");
    assert_eq!(f.committed().await, 0);
}
#[tokio::test]
async fn setup_probe_of_a_generation_model_is_not_cut_to_the_four_second_setup_bound() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    // A subscription probe starts the CLI before the model answers; the
    // fixture's six-second reply stands in for that start-up time.
    let f = Fixture::new().await;
    f.policies(120_000).await;
    f.account_key().await;
    let m = f.model.clone();
    let draft = f
        .ok(
            "PATCH",
            "/settings/model-surfaces/memory.usefulness_judge/assignment",
            0,
            json!({"action":"draft","assignment":{"state":"model","selection":m}}),
        )
        .await;
    f.server.behavior.store(12, Ordering::SeqCst);
    let test = f
        .ok(
            "POST",
            "/settings/model-surfaces/memory.usefulness_judge/test",
            draft["revision"].as_i64().unwrap(),
            Value::Null,
        )
        .await;
    assert_eq!(test["verified"], true, "setup state: {}", test["state"]);
}
#[tokio::test]
async fn setup_tests_each_schema_and_preserves_draft_when_adapter_mode_is_missing() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = Fixture::modes(
        Mode::ALL
            .into_iter()
            .filter(|m| *m != Mode::Entities)
            .collect(),
    )
    .await;
    f.policies(120_000).await;
    f.account_key().await;
    let m = f.model.clone();
    let path = "/settings/model-surfaces/memory.distill/assignment";
    let draft = f
        .ok(
            "PATCH",
            path,
            0,
            json!({"action":"draft","assignment":{"state":"model","selection":m}}),
        )
        .await;
    let rev = draft["revision"].as_i64().unwrap();
    let test = f
        .ok(
            "POST",
            "/settings/model-surfaces/memory.distill/test",
            rev,
            Value::Null,
        )
        .await;
    assert_eq!(test["verified"], false);
    assert_eq!(test["purpose"], "setup");
    assert_eq!(f.server.calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        f.call("PATCH", path, rev, json!({"action":"apply"}))
            .await
            .status,
        409
    );
    let state = f
        .ok("GET", "/settings/model-surfaces", 0, Value::Null)
        .await;
    let s = state["surfaces"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["surface"] == "memory.distill")
        .unwrap();
    assert_eq!(s["active"]["state"], "unconfigured");
    assert!(s["draft"].is_object());
}
#[tokio::test]
async fn revoked_erased_paused_and_provider_policy_changed_during_response_never_commit() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    for change in [
        "source_cleanup",
        "erase",
        "pause",
        "provider",
        "credential",
        "assignment",
    ] {
        let f = Fixture::new().await;
        f.configure().await;
        let worker = f.worker();
        let input: Request = serde_json::from_value(synthetic(Mode::Distill)).unwrap();
        let id = f.submit(&worker, Mode::Distill, vec![input]).await;
        f.server.behavior.store(4, Ordering::SeqCst);
        let running = tokio::spawn(async move { worker.run_one().await });
        tokio::time::timeout(Duration::from_secs(2), f.server.started.notified())
            .await
            .unwrap();
        match change {
            "source_cleanup" | "erase" => {
                let mut tx = f.pool.begin().await.unwrap();
                sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id,source_incarnation) VALUES($1,$2,$3,1,$4,$5)").bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(Uuid::new_v4()).bind(f.record.lineage_id).bind(f.source.incarnation_id).execute(&mut *tx).await.unwrap();
                if change == "source_cleanup" {
                    // Source history is immutable. Cleanup may scrub payloads
                    // only after the source's erasure fence is recorded.
                    sqlx::query("UPDATE memory_item_sources SET payload=NULL WHERE tenant_id=$1 AND incarnation_id=$2").bind(f.scope.tenant_id).bind(f.source.incarnation_id).execute(&mut *tx).await.unwrap();
                }
                tx.commit().await.unwrap();
            }
            "pause" => {
                sqlx::query("UPDATE memory_item_store_state SET paused=true,policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
            }
            "provider" => {
                sqlx::query("UPDATE memory_provider_policies SET policy=jsonb_set(policy,'{cloud_allowed}','false'::jsonb),revision=revision+1 WHERE scope_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
            }
            "assignment" => {
                sqlx::query("UPDATE memory_provider_assignments SET active_revision=active_revision+1 WHERE binding_id=$1 AND surface='memory.distill'").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
            }
            "credential" => {
                sqlx::query("UPDATE memory_provider_account_credentials SET revoked=true,sealed=NULL,revision=revision+1 WHERE tenant_id=$1").bind(f.scope.tenant_id).execute(&f.pool).await.unwrap();
            }
            _ => unreachable!(),
        }
        let _ = tokio::time::timeout(Duration::from_secs(2), running)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(f.committed().await, 0, "{change}");
        let copies:i64=sqlx::query_scalar("SELECT count(*) FROM memory_provider_usage WHERE purpose='learning' AND response IS NOT NULL").fetch_one(&f.pool).await.unwrap();
        assert_eq!(copies, 0, "{change}");
        let state: String = sqlx::query_scalar("SELECT state FROM memory_jobs WHERE id=$1")
            .bind(id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
        assert_ne!(state, "succeeded", "{change}");
    }
}
#[tokio::test]
async fn paused_input_is_rejected_before_egress_and_erasure_scrubs_committed_response() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let mut f = Fixture::new().await;
    f.configure().await;
    assert_eq!(f.run(Mode::Distill).await.state, "succeeded");
    let mut families = jobs::family::Registry::default();
    families
        .register(jobs::family::FAMILY, Arc::new(f.worker()))
        .unwrap();
    f.service.register_generation_family(&mut families).unwrap();
    let ports = families.require(artifacts::FAMILIES).unwrap();
    assert_eq!(ports.len(), 2);
    let exported = ports[1]
        .export_page(&f.scope, &f.fence, None)
        .await
        .unwrap();
    let learning = exported["usage"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["purpose"] == "learning")
        .unwrap();
    assert_eq!(learning["generation_mode"], "distill");
    assert!(learning["job_id"].is_string());
    assert_eq!(learning["external_retention"], "collection_denied");
    let ledger = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id,source_incarnation) VALUES($1,$2,$3,1,$4,$5)").bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(ledger).bind(f.record.lineage_id).bind(f.source.incarnation_id).execute(&f.pool).await.unwrap();
    for port in ports {
        assert!(port
            .verify_absent(&f.scope, &f.fence, ledger)
            .await
            .unwrap());
        assert!(port.erase_batch(&f.scope, &f.fence, ledger).await.unwrap());
    }
    sqlx::query("UPDATE memory_item_store_state SET paused=true,policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.paused = true;
    f.fence.policy_epochs = vec![2, 1, 1];
    let before = f.server.calls.load(Ordering::SeqCst);
    let result = f
        .worker()
        .submit(Submission {
            version: VERSION,
            kind: "memory.consolidate".into(),
            reference: f.reference(),
            idempotency_key: Uuid::new_v4(),
            payload: json!({"requests":[synthetic(Mode::Distill)]}),
        })
        .await;
    assert_eq!(result.err(), Some(jobs::Error::Denied));
    assert_eq!(f.server.calls.load(Ordering::SeqCst), before);
}
#[tokio::test]
async fn timeout_reuses_uncertain_effect_without_second_provider_call() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = Fixture::new().await;
    f.configure().await;
    f.policies(1000).await;
    f.server.behavior.store(4, Ordering::SeqCst);
    let before = f.server.calls.load(Ordering::SeqCst);
    // EX-169: this case is about the provider timeout, not lease expiry. Under
    // host load the 30 second production lease could run out first.
    let worker = f.worker().with_lease(Duration::from_secs(3600));
    let id = f
        .submit(
            &worker,
            Mode::Usefulness,
            vec![serde_json::from_value(synthetic(Mode::Usefulness)).unwrap()],
        )
        .await;
    sqlx::query("UPDATE memory_jobs SET max_attempts=1 WHERE id=$1")
        .bind(id)
        .execute(&f.pool)
        .await
        .unwrap();
    worker.run_one().await.unwrap();
    let receipt = worker.status(&f.scope, &f.fence, id).await.unwrap();
    assert_eq!(receipt.state, "failed");
    assert_eq!(receipt.reason.as_deref(), Some("outcome_unknown"));
    assert_eq!(f.committed().await, 0);
    assert!(!f.worker().run_one().await.unwrap());
    assert_eq!(
        f.worker()
            .retry(&f.scope, &f.fence, receipt.id, receipt.revision)
            .await
            .err(),
        Some(jobs::Error::Conflict)
    );
    assert_eq!(f.server.calls.load(Ordering::SeqCst) - before, 1);
    assert_eq!(
        f.worker()
            .status(&f.scope, &f.fence, receipt.id)
            .await
            .unwrap()
            .state,
        "failed"
    );
}

#[tokio::test]
async fn bounded_recall_uses_configured_generation_under_recall_grant_without_retries() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let mut f = Fixture::modes(Mode::ALL.into_iter().chain([Mode::BoundedRecall]).collect()).await;
    f.configure().await;
    f.scope.capabilities = vec!["recall".into()];
    f.scope.grant_revision=sqlx::query_scalar("UPDATE memory_facade_grants SET capabilities=$3,revision=revision+1 WHERE binding_id=$1 AND actor_id=$2 RETURNING revision")
        .bind(f.scope.binding_id).bind(f.scope.actor_id).bind(&f.scope.capabilities).fetch_one(&f.pool).await.unwrap();
    f.fence.mode = memory_protocol::memory::Mode::ReadOnly;
    f.fence.policy_epochs[0] = 2;
    sqlx::query("UPDATE memory_item_store_state SET mode='read_only',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    let handle = f
        .service
        .bind_generation(&f.scope, &f.fence, Mode::BoundedRecall)
        .await
        .unwrap();
    let mut reference = f.reference();
    reference.purpose = Purpose::Recall;
    reference.sources.clear();
    let before = f.server.calls.load(Ordering::SeqCst);
    let value = handle
        .call(
            &Permit {
                reference: &reference,
                effect_id: Uuid::new_v4(),
                internal: true,
            },
            Mode::BoundedRecall.surface().key(),
            &synthetic(Mode::BoundedRecall),
        )
        .await
        .unwrap();
    assert_eq!(value["output"]["action"], "abstain");
    assert_eq!(f.server.calls.load(Ordering::SeqCst) - before, 1);
    assert_eq!(
        f.server.bodies.lock().await.last().unwrap()["max_tokens"],
        1024
    );
    // Even confirmed unsent failures are terminal for this optional mode.
    f.adapter.unsent.store(1, Ordering::SeqCst);
    let before = f.adapter.attempts.load(Ordering::SeqCst);
    assert!(handle
        .call(
            &Permit {
                reference: &reference,
                effect_id: Uuid::new_v4(),
                internal: true
            },
            Mode::BoundedRecall.surface().key(),
            &synthetic(Mode::BoundedRecall)
        )
        .await
        .is_err());
    assert_eq!(f.adapter.attempts.load(Ordering::SeqCst) - before, 1);
    f.server.behavior.store(5, Ordering::SeqCst);
    let before = f.server.calls.load(Ordering::SeqCst);
    assert!(handle
        .call(
            &Permit {
                reference: &reference,
                effect_id: Uuid::new_v4(),
                internal: true
            },
            Mode::BoundedRecall.surface().key(),
            &synthetic(Mode::BoundedRecall)
        )
        .await
        .is_err());
    assert_eq!(
        f.server.calls.load(Ordering::SeqCst) - before,
        1,
        "provider quota cannot retry"
    );
}

#[tokio::test]
async fn automatic_grading_switch_keeps_learn_ready_and_other_models_working() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let mut f = Fixture::new().await;
    f.configure().await;
    let registry = f.registry(Some(Mode::Usefulness));
    f.service = f.service.clone().with_generation_workers(&registry);
    sqlx::query("UPDATE memory_usefulness_grading SET enabled=false WHERE singleton")
        .execute(&f.pool)
        .await
        .unwrap();
    let settings = f
        .ok("GET", "/settings/model-surfaces", 0, Value::Null)
        .await;
    let grade = settings["surfaces"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["surface"] == Surface::UsefulnessJudge.key())
        .unwrap();
    assert_eq!(grade["required"], false);
    for mode in settings["generation_modes"].as_array().unwrap() {
        if mode["mode"] == "usefulness" {
            assert_eq!(mode["required"], false);
            assert_eq!(mode["state"], "switched_off");
        } else {
            assert_eq!(mode["state"], "ready", "{mode}");
        }
    }
    let worker = f.worker();
    let submission = Submission {
        version: VERSION,
        kind: "memory.usefulness_judge".into(),
        reference: f.reference(),
        idempotency_key: Uuid::new_v4(),
        payload: Value::Null,
    };
    assert!(matches!(
        worker.submit(submission).await,
        Err(jobs::Error::Denied)
    ));
    for mode in [Mode::Distill, Mode::Quality] {
        assert_eq!(f.run(mode).await.state, "succeeded");
    }
    let usage: Vec<(String, i64)> = sqlx::query_as(
        "SELECT surface,count(*) FROM memory_provider_usage WHERE purpose='learning' GROUP BY surface ORDER BY surface"
    ).fetch_all(&f.pool).await.unwrap();
    assert_eq!(
        usage,
        vec![
            ("memory.distill".into(), 1),
            ("memory.distill_quality_judge".into(), 1)
        ]
    );
}
