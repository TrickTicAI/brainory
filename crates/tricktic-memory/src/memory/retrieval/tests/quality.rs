use super::*;
use crate::memory::quality::{Case, Quality};
async fn learn_fixture() -> Fixture {
    let mut f = fixture().await;
    f.scope.capabilities.push("memory.manage_cases".into());
    sqlx::query("UPDATE memory_facade_grants SET capabilities=$2 WHERE id=$1")
        .bind(f.grant)
        .bind(&f.scope.capabilities)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs = vec![2, 1, 1];
    f
}
#[tokio::test]
async fn reviewed_cases_replay_without_learning_and_erasure_removes_evidence() {
    use crate::memory::{evidence::Evidence, jobs::family::Family};
    let mut f = learn_fixture().await;
    let quality = Quality::new(f.store.clone());
    let recalled = f
        .retrieval
        .recall(&f.scope, &f.fence, query(), false)
        .await
        .unwrap();
    let case = Case {
        source_receipt: serde_json::from_value(recalled["recall_id"].clone()).unwrap(),
        query: query(),
        expected_ids: vec![f.record.id.clone()],
        expected_abstention: false,
        reviewed: true,
        review_note: "Owner-reviewed synthetic fixture".into(),
    };
    let mut unreviewed = case.clone();
    unreviewed.reviewed = false;
    assert_eq!(
        quality
            .save_case(&f.scope, &f.fence, None, 0, unreviewed)
            .await
            .unwrap_err(),
        Error::Invalid
    );
    let saved = quality
        .save_case(&f.scope, &f.fence, None, 0, case)
        .await
        .unwrap();
    let id = serde_json::from_value(saved["id"].clone()).unwrap();
    let report = quality
        .replay_case(&f.scope, &f.fence, id, 1, false)
        .await
        .unwrap();
    assert_eq!(report["status"], "completed");
    assert_eq!(report["passed"], true);
    assert_eq!(report["replay_fidelity"], "exact");
    let labels: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_feedback WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(labels, 0);
    assert_eq!(
        quality.cases(&f.scope, &f.fence).await.unwrap()["cases"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // Feedback/configuration can advance the current retrieval snapshot after
    // owner review. Exact historical replay must stay honest; the separately
    // named current-corpus comparison still tests the retained regression.
    sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    assert_eq!(
        quality
            .replay_case(&f.scope, &f.fence, id, 1, false)
            .await
            .unwrap()["status"],
        "unavailable"
    );
    let current = quality
        .current_case(&f.scope, &f.fence, id, 1)
        .await
        .unwrap();
    assert_eq!(current["passed"], true);
    assert_eq!(current["replay_fidelity"], "current_corpus");
    let family = Evidence::new(f.store.clone(), false);
    let exported = family.export_page(&f.scope, &f.fence, None).await.unwrap();
    assert!(exported["rows"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["kind"] == "recall_case" && !r["payload"]["query"].is_null()));
    assert!(!exported.to_string().contains("request_mac"));
    let erased_job = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id) VALUES($1,$2,$3,1,$4)").bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(erased_job).bind(f.record.lineage_id).execute(&f.pool).await.unwrap();
    let retained: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_quality_cases WHERE binding_id=$1 AND query IS NOT NULL",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(retained, 0);
    let artifacts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_quality_case_replays WHERE case_id=$1 AND report IS NOT NULL",
    )
    .bind(id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(artifacts, 0);
    assert!(family
        .verify_absent(&f.scope, &f.fence, erased_job)
        .await
        .unwrap());
    // Restoring an older content copy never restores deletion permission. The
    // independently retained ledger must scrub the restored evidence again.
    sqlx::query("UPDATE memory_quality_cases SET query='{}',source_ids=$2 WHERE id=$1")
        .bind(id)
        .bind(vec![f.record.id])
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(!family
        .verify_absent(&f.scope, &f.fence, erased_job)
        .await
        .unwrap());
    sqlx::query("UPDATE memory_item_store_state SET deletion_watermark=1 WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    f.fence.deletion_watermark = 1;
    family
        .apply_restore_ledger(&f.scope, &f.fence, 1)
        .await
        .unwrap();
    assert!(family
        .verify_absent(&f.scope, &f.fence, erased_job)
        .await
        .unwrap());
}
#[tokio::test]
async fn quality_schedule_is_opt_in_and_scorecard_does_not_invent_history() {
    // The scheduler leases across all bindings in this memory home.
    let (pool, _scratch) = crate::db::scratch::ScratchDatabase::migrated("qualitydue").await;
    let f = empty_fixture_with_pool(pool).await;
    import(&f, vec![version(f.record.clone())]).await.unwrap();
    let quality = Quality::new(f.store.clone());
    assert_eq!(
        Quality::run_due(
            &crate::memory::runtime_authority::RuntimeAuthority::owned_fixture(f.pool.clone())
        )
        .await
        .unwrap(),
        0
    );
    let midnight = OffsetDateTime::now_utc()
        .date()
        .with_time(time::Time::MIDNIGHT)
        .assume_utc();
    assert_eq!(
        quality
            .snapshot_day(&f.scope, &f.fence, midnight)
            .await
            .unwrap()["status"],
        "before_registration"
    );
    quality
        .configure(&f.scope, &f.fence, true, 86400)
        .await
        .unwrap();
    // A disabled runtime must not lease or update a due schedule.
    let schedule = || async {
        sqlx::query_scalar::<_, Value>("SELECT jsonb_build_object('generation',generation,'next_at',next_at,'last_state',last_state) FROM memory_quality_schedules WHERE binding_id=$1")
            .bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap()
    };
    let before = schedule().await;
    assert_eq!(
        Quality::run_due(
            &crate::memory::runtime_authority::RuntimeAuthority::unavailable(f.pool.clone())
        )
        .await,
        Err(Error::Unavailable)
    );
    assert_eq!(schedule().await, before);
    // Merely constructing a fixture runtime never qualifies non-fixture rows.
    sqlx::query("UPDATE memory_item_store_state SET fixture_only=false WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        Quality::run_due(
            &crate::memory::runtime_authority::RuntimeAuthority::owned_fixture(f.pool.clone())
        )
        .await
        .unwrap(),
        0
    );
    assert_eq!(schedule().await, before);
    sqlx::query("UPDATE memory_item_store_state SET fixture_only=true WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        Quality::run_due(
            &crate::memory::runtime_authority::RuntimeAuthority::owned_fixture(f.pool.clone())
        )
        .await
        .unwrap(),
        1
    );
    let state: String =
        sqlx::query_scalar("SELECT last_state FROM memory_quality_schedules WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(state, "completed");
    assert_eq!(
        Quality::run_due(
            &crate::memory::runtime_authority::RuntimeAuthority::owned_fixture(f.pool.clone())
        )
        .await
        .unwrap(),
        0
    );
    let idle_daily_runs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_quality_runs WHERE binding_id=$1 AND kind='causal_ab'",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(idle_daily_runs, 0);
    let status = quality.alarms(&f.scope, &f.fence).await.unwrap();
    assert!(status["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["code"] == "retrieval_no_data" && v["active"] == false));
    assert_eq!(status["retrieval_sample"], "no_cases");
    let card = quality.scorecard(&f.scope, &f.fence, 30).await.unwrap();
    assert!(card["today"]["scores"]["overall"].is_null());
    assert!(card["series"].as_array().unwrap().is_empty());
    sqlx::query("UPDATE memory_facade_bindings SET registered_at=clock_timestamp()-interval '2 days' WHERE id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    let snapshot = quality
        .snapshot_day(&f.scope, &f.fence, midnight)
        .await
        .unwrap();
    assert_eq!(
        snapshot,
        quality
            .snapshot_day(&f.scope, &f.fence, midnight)
            .await
            .unwrap()
    );
    let card = quality.scorecard(&f.scope, &f.fence, 30).await.unwrap();
    assert_eq!(card["series"].as_array().unwrap().len(), 1);
    // An expired grant cannot silently be upgraded by the schedule dispatcher.
    sqlx::query("UPDATE memory_facade_grants SET expires_at=clock_timestamp()-interval '1 second' WHERE id=$1").bind(f.grant).execute(&f.pool).await.unwrap();
    sqlx::query(
        "UPDATE memory_quality_schedules SET next_at=clock_timestamp() WHERE binding_id=$1",
    )
    .bind(f.scope.binding_id)
    .execute(&f.pool)
    .await
    .unwrap();
    Quality::run_due(
        &crate::memory::runtime_authority::RuntimeAuthority::owned_fixture(f.pool.clone()),
    )
    .await
    .unwrap();
    let state: String =
        sqlx::query_scalar("SELECT last_state FROM memory_quality_schedules WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(state, "blocked_policy_or_unavailable");
}

#[tokio::test]
async fn quality_tick_keeps_scorecard_and_skips_retired_runs() {
    let f = learn_fixture().await;
    let quality = Quality::new(f.store.clone());
    quality.tick(&f.scope, &f.fence).await.unwrap();
    let card = quality.scorecard(&f.scope, &f.fence, 1).await.unwrap();
    assert!(card["today"]["scores"].is_object());
    let (pulses, thresholds, schedules): (i64, i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER(WHERE kind='pulse'), count(*) FILTER(WHERE kind='thresholds'),
         (SELECT count(*) FROM memory_benchmark_schedules WHERE binding_id=$1)
         FROM memory_quality_runs WHERE binding_id=$1",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!((pulses, thresholds, schedules), (1, 0, 0));
}

#[tokio::test]
async fn improvement_checks_use_daily_runs_and_retain_failure_reasons() {
    let f = fixture().await;
    let quality = Quality::new(f.store.clone());
    for (kind, offset, state, report) in [
        (
            "thresholds",
            0,
            "completed",
            json!({"source":"f1_sweep","reason":"Computed today's recommendation."}),
        ),
        (
            "promotion_audit",
            0,
            "completed",
            json!({"sample_size":10,"precision":0.9,"precision_threshold":0.9}),
        ),
        ("live_v1", 0, "completed", json!({"p_at_1":0.8})),
        ("live_v1", 7, "completed", json!({"p_at_1":0.7})),
        ("pulse", 1, "completed", json!({})),
    ] {
        sqlx::query("INSERT INTO memory_quality_runs(id,binding_id,kind,day,state,report) VALUES($1,$2,$3,(now() AT TIME ZONE 'UTC')::date-$4::int,$5,$6)")
            .bind(Uuid::new_v4()).bind(f.scope.binding_id).bind(kind).bind(offset).bind(state).bind(report).execute(&f.pool).await.unwrap();
    }
    let card = quality.scorecard(&f.scope, &f.fence, 1).await.unwrap();
    let c = &card["today"]["scores"]["improvement_checks"];
    assert_eq!(c["thresholds_tuned"]["pass"], true);
    assert_eq!(c["audit_or_tune"]["pass"], true);
    assert_eq!(c["live_precision_not_worse"]["pass"], true);
    assert_eq!(c["no_old_pulse_alarms"]["status"], "insufficient_data");
    sqlx::query("UPDATE memory_quality_runs SET report='{\"sample_size\":10,\"precision\":0.8,\"precision_threshold\":0.9}' WHERE kind='promotion_audit' AND binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    sqlx::query(
        "UPDATE memory_quality_runs SET day=(now() AT TIME ZONE 'UTC')::date WHERE kind='pulse' AND binding_id=$1",
    )
    .bind(f.scope.binding_id)
    .execute(&f.pool)
    .await
    .unwrap();
    let card = quality.scorecard(&f.scope, &f.fence, 1).await.unwrap();
    assert_eq!(
        card["today"]["scores"]["improvement_checks"]["audit_or_tune"]["pass"],
        false
    );
    assert_eq!(
        card["today"]["scores"]["improvement_checks"]["no_old_pulse_alarms"]["pass"],
        true
    );
}

/// EX-67: a replay is recorded running, inspected by ID and cancellable while
/// it runs; a cancelled replay keeps no late result.
#[tokio::test]
async fn replays_are_inspectable_and_cancellable_while_running() {
    let f = learn_fixture().await;
    let quality = Quality::new(f.store.clone());
    let recalled = f
        .retrieval
        .recall(&f.scope, &f.fence, query(), false)
        .await
        .unwrap();
    let case = Case {
        source_receipt: serde_json::from_value(recalled["recall_id"].clone()).unwrap(),
        query: query(),
        expected_ids: vec![f.record.id.clone()],
        expected_abstention: false,
        reviewed: true,
        review_note: "Owner-reviewed synthetic fixture".into(),
    };
    let saved = quality
        .save_case(&f.scope, &f.fence, None, 0, case)
        .await
        .unwrap();
    let case: Uuid = serde_json::from_value(saved["id"].clone()).unwrap();
    let report = quality
        .replay_case(&f.scope, &f.fence, case, 1, false)
        .await
        .unwrap();
    let id: Uuid = serde_json::from_value(report["id"].clone()).unwrap();
    let done = quality.replay_status(&f.scope, &f.fence, id).await.unwrap();
    assert_eq!(done["status"], "completed");
    assert_eq!(done["fidelity"], "exact");
    assert_eq!(done["passed"], true);
    assert_eq!(done["returned"], 1);
    assert_eq!(done["revision"], 2);
    assert_eq!(done["allowed_actions"], json!([]));
    assert_eq!(done["cost"]["amount"], 0);
    assert!(done["latency_ms"].is_i64());
    assert!(!done.to_string().contains(&f.record.content), "no content");
    assert_eq!(
        quality
            .cancel_replay(&f.scope, &f.fence, id, 2)
            .await
            .unwrap_err(),
        Error::Conflict,
        "a finished replay cannot be cancelled"
    );

    let running = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_quality_case_replays(id,case_id,case_revision,status,actor_id) VALUES($1,$2,1,'running',$3)")
        .bind(running).bind(case).bind(f.scope.actor_id).execute(&f.pool).await.unwrap();
    let live = quality
        .replay_status(&f.scope, &f.fence, running)
        .await
        .unwrap();
    assert_eq!(live["status"], "running");
    assert_eq!(live["fidelity"], "unavailable");
    assert_eq!(live["allowed_actions"], json!(["cancel"]));
    assert_eq!(
        quality
            .cancel_replay(&f.scope, &f.fence, running, 2)
            .await
            .unwrap_err(),
        Error::Conflict,
        "stale revision"
    );
    let cancelled = quality
        .cancel_replay(&f.scope, &f.fence, running, 1)
        .await
        .unwrap();
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(cancelled["revision"], 2);
    // Retrieval finishing after the cancel does not bring the result back.
    let (exists, closed) = quality
        .finish_replay(
            &f.scope,
            &f.fence,
            running,
            "completed",
            Some(&json!({"status":"completed","passed":true})),
            3,
        )
        .await
        .unwrap();
    assert!(exists && !closed);
    let after = quality
        .replay_status(&f.scope, &f.fence, running)
        .await
        .unwrap();
    assert_eq!(after["status"], "cancelled");
    assert!(after["passed"].is_null());

    // A replay left running by a stopped process is reported, not polled forever.
    let stuck = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_quality_case_replays(id,case_id,case_revision,status,actor_id,created_at) VALUES($1,$2,1,'running',$3,now()-interval '5 minutes')")
        .bind(stuck).bind(case).bind(f.scope.actor_id).execute(&f.pool).await.unwrap();
    let stuck = quality
        .replay_status(&f.scope, &f.fence, stuck)
        .await
        .unwrap();
    assert_eq!(stuck["status"], "unavailable");
    assert_eq!(stuck["allowed_actions"], json!([]));
    assert_eq!(
        quality
            .replay_status(&f.scope, &f.fence, Uuid::new_v4())
            .await
            .unwrap_err(),
        Error::NotFound
    );
}

/// EX-67: a synthetic caller's recall is marked on its receipt, so the
/// delivery ledger and the scoreboard can tell it from user traffic.
#[tokio::test]
async fn synthetic_recalls_are_marked_on_their_receipts() {
    let f = learn_fixture().await;
    for (source, expected) in [
        (Some("probe"), "probe"),
        (Some("recall_test"), "replay"),
        (Some("setup"), "setup"),
        (None, "user"),
    ] {
        let mut q = query();
        q.query_source = source.map(str::to_owned);
        f.retrieval
            .recall(&f.scope, &f.fence, q, false)
            .await
            .unwrap();
        let insight = crate::memory::insight::Insight::new(f.store.clone());
        let page = insight
            .injections(&f.scope, &f.fence, Some("limit=1"))
            .await
            .unwrap();
        assert_eq!(
            page["injections"][0]["purpose"], expected,
            "{source:?}: {page}"
        );
    }
    let learning: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_retrieval_receipts WHERE binding_id=$1 AND traffic IS NOT NULL AND learning_allowed",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(learning, 0, "synthetic recalls never teach");
}

#[tokio::test]
async fn reliability_rates_are_project_day_scoped_and_alarm_on_failure() {
    let f = fixture().await;
    let quality = Quality::new(f.store.clone());
    let now = OffsetDateTime::now_utc();
    sqlx::query("INSERT INTO memory_recall_observations(id,binding_id,automatic,deadline_at,finished_at,outcome) SELECT gen_random_uuid(),$1,false,clock_timestamp(),clock_timestamp(),CASE WHEN n<=2 THEN 'failed' WHEN n<=6 THEN 'degraded' ELSE 'succeeded' END FROM generate_series(1,22) n")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    // Yesterday and a different binding must not leak into today's denominator.
    sqlx::query("INSERT INTO memory_recall_observations(id,binding_id,automatic,created_at,deadline_at,finished_at,outcome) VALUES(gen_random_uuid(),$1,true,$2-interval '1 day',$2-interval '1 day',$2-interval '1 day','failed')")
        .bind(f.scope.binding_id).bind(now).execute(&f.pool).await.unwrap();
    let other = fixture().await;
    other
        .retrieval
        .recall(&other.scope, &other.fence, query(), false)
        .await
        .unwrap();
    let report = quality
        .report_at(&f.scope, &f.fence, OffsetDateTime::now_utc())
        .await
        .unwrap();
    let v = &report["lookup_reliability"];
    assert_eq!(v["requests"], 22);
    assert_eq!(v["failed"], 2);
    assert_eq!(v["degraded"], 4);
    assert_eq!(v["degraded_rate"], 0.2);
    assert_eq!(
        v["providers"]["memory.embedding"]["failure_rate"],
        Value::Null
    );
    assert_eq!(v["alarms"]["recall_failure_rate_high"], true);
    assert_eq!(v["alarms"]["recall_degraded_rate_high"], true);
    let alarms = quality.alarms(&f.scope, &f.fence).await.unwrap();
    assert!(alarms["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["code"] == "recall_failure_rate_high" && a["active"] == true));
}

#[tokio::test]
async fn grader_samples_are_blinded_owner_only_and_reviews_preserve_labels() {
    let f = learn_fixture().await;
    let quality = Quality::new(f.store.clone());
    let source = Uuid::new_v4();
    let session = Uuid::new_v4();
    let admission = Uuid::new_v4();
    let handoff = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_capture_sources(id,binding_id,actor_id,session_id,host_id,workspace_id,repository_id,observation,agent,incarnation,lineage) VALUES($1,$2,$3,$4,$1,$1,$5,'{}','codex',$1,$1)")
        .bind(source).bind(f.scope.binding_id).bind(f.scope.actor_id).bind(session).bind(f.scope.repository_id).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_capture_admissions(id,source_id,generation,start_offset,end_offset,fence,scope,credential_id,observation,expires_at) VALUES($1,$2,$1,0,10,$3,$4,$5,'{}',now()+interval '1 hour')")
        .bind(admission).bind(source).bind(json!(f.fence)).bind(json!(f.scope)).bind(f.grant).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_capture_handoffs(id,source_id,admission_id,generation,start_offset,end_offset,phase,payload) VALUES($1,$2,$3,$3,0,10,'final',$4)")
        .bind(handoff).bind(source).bind(admission).bind(json!({"handoff":{"summary":"Used database backup encryption and verified restore."}})).execute(&f.pool).await.unwrap();
    for n in 0..24 {
        let receipt = Uuid::new_v4();
        let signal = ["positive", "negative", "mixed"][n % 3];
        sqlx::query("INSERT INTO memory_retrieval_receipts(id,binding_id,actor_id,purpose,source_revision,selection,learning_allowed,hook,confirmed_at,emitted_positions,query_text,session_id) VALUES($1,$2,$3,'recall',1,$4,true,true,now(),ARRAY[1],'Repair database backup',$5)")
            .bind(receipt).bind(f.scope.binding_id).bind(f.scope.actor_id).bind(json!([{"id":f.record.id,"revision":f.record.revision}])).bind(session).execute(&f.pool).await.unwrap();
        sqlx::query("INSERT INTO memory_feedback(id,binding_id,tenant_id,receipt_id,item_id,item_revision,source,signal,score,actor_id,handoff_id) VALUES($1,$2,$3,$4,$5,$6,'judged.v1',$7,0,$8,$9)")
            .bind(Uuid::new_v4()).bind(f.scope.binding_id).bind(f.scope.tenant_id).bind(receipt).bind(&f.record.id).bind(f.record.revision).bind(signal).bind(f.scope.actor_id).bind(handoff).execute(&f.pool).await.unwrap();
    }
    let samples = quality.grader_samples(&f.scope, &f.fence).await.unwrap();
    assert_eq!(samples["cases"].as_array().unwrap().len(), 20);
    assert!(samples["cases"][0]["signal"].is_null());
    assert!(samples["cases"][0]["owner_verdict"].is_null());
    let id: Uuid = serde_json::from_value(samples["cases"][0]["id"].clone()).unwrap();
    let mut agent = f.scope.clone();
    agent.actor_kind = ActorKind::Agent;
    assert_eq!(
        quality.grader_samples(&agent, &f.fence).await.unwrap_err(),
        Error::Denied
    );
    assert_eq!(
        quality
            .grade_sample(&agent, &f.fence, "no", id, "positive")
            .await
            .unwrap_err(),
        Error::Denied
    );
    let before: String = sqlx::query_scalar("SELECT signal FROM memory_feedback WHERE id=$1")
        .bind(id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    let saved = quality
        .grade_sample(&f.scope, &f.fence, "review-once", id, "negative")
        .await
        .unwrap();
    assert_eq!(
        saved,
        quality
            .grade_sample(&f.scope, &f.fence, "review-once", id, "negative")
            .await
            .unwrap()
    );
    assert_eq!(saved["calibration_changed"], false);
    let after: String = sqlx::query_scalar("SELECT signal FROM memory_feedback WHERE id=$1")
        .bind(id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(before, after);
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_grader_reviews WHERE feedback_id=$1")
            .bind(id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(count, 1);
    sqlx::query("UPDATE memory_capture_sources SET excluded=true WHERE id=$1")
        .bind(source)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        quality.grader_samples(&f.scope, &f.fence).await.unwrap()["cases"],
        json!([])
    );
    assert_eq!(
        quality
            .grade_sample(&f.scope, &f.fence, "excluded", id, "positive")
            .await
            .unwrap_err(),
        Error::NotFound
    );
}
