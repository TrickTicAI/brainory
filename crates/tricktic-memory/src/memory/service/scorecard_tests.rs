use super::ade_routes_tests::owner;
use super::*;
use axum::body::Body;
use tower::ServiceExt;

async fn get(a: &Authority, token: &str, path: &str) -> (StatusCode, Value) {
    let response = a
        .clone()
        .router()
        .oneshot(
            axum::http::Request::builder()
                .uri(path)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

async fn sibling(a: &Authority, s: &Scope, actor: Uuid, inspect: bool) -> (Uuid, Uuid) {
    let binding = Uuid::new_v4();
    let grant = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id,registered_at) VALUES($1,$2,$3,'project',$4,now()-interval '40 days')")
        .bind(binding).bind(s.tenant_id).bind(Uuid::new_v4()).bind(format!("project-{binding}")).execute(&a.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode) VALUES($1,false,ARRAY[1,1,1],1,true,'learn')").bind(binding).execute(&a.pool).await.unwrap();
    let caps = if inspect {
        vec!["memory.inspect"]
    } else {
        vec!["recall"]
    };
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,expires_at) VALUES($1,$2,$3,'owner',$1,$4,ARRAY['normal'],now()+interval '1 hour')")
        .bind(grant).bind(binding).bind(actor).bind(caps).execute(&a.pool).await.unwrap();
    (binding, grant)
}

#[tokio::test]
async fn account_report_filters_grants_and_preserves_missing_data() {
    let o = owner("project").await;
    let (visible, grant) = sibling(&o.authority, &o.scope, o.scope.actor_id, true).await;
    sibling(&o.authority, &o.scope, Uuid::new_v4(), true).await;
    sibling(&o.authority, &o.scope, o.scope.actor_id, false).await;
    let other = owner("project").await;
    let (status, value) = get(&o.authority, &o.ade, "/api/v1/memory/scorecard/report").await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(
        value["contract_version"],
        super::super::quality::report::VERSION
    );
    assert_eq!(value["projects"].as_array().unwrap().len(), 2);
    assert!(value["projects"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["binding_id"] == json!(visible)));
    assert!(!value
        .to_string()
        .contains(&other.scope.binding_id.to_string()));
    assert!(value["summary"]["scores"]["overall"]["value"].is_null());
    assert!(value["projects"][0]["daily_summary"]["reason"].is_string());
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=now() WHERE id=$1")
        .bind(grant)
        .execute(&o.pool)
        .await
        .unwrap();
    assert_eq!(
        get(&o.authority, &o.ade, "/api/v1/memory/scorecard/report")
            .await
            .1["projects"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let (_, _, _, _, agent) = super::tests::fixture().await;
    assert_eq!(
        get(&o.authority, &agent, "/api/v1/memory/scorecard/report")
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        get(
            &o.authority,
            &o.ade,
            "/api/v1/memory/scorecard/report?account=other"
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    sqlx::query("UPDATE memory_service_credentials SET revoked_at=now() WHERE token_hash=$1")
        .bind(crate::auth::hash_secret(&o.ade))
        .execute(&o.pool)
        .await
        .unwrap();
    assert_eq!(
        get(&o.authority, &o.ade, "/api/v1/memory/scorecard/report")
            .await
            .0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn daily_summary_is_after_snapshot_immutable_and_served_by_adapter() {
    let o = owner("project").await;
    let quality = crate::memory::quality::Quality::new(o.authority.store.clone());
    let midnight = time::OffsetDateTime::now_utc()
        .date()
        .with_time(time::Time::MIDNIGHT)
        .assume_utc();
    sqlx::query("UPDATE memory_facade_bindings SET registered_at=$2 WHERE id=$1")
        .bind(o.scope.binding_id)
        .bind(midnight - time::Duration::days(40))
        .execute(&o.pool)
        .await
        .unwrap();
    // Rejections count decision events, not the candidate's creation day.
    let candidate = format!("memcand_{}", Uuid::new_v4());
    sqlx::query("INSERT INTO memory_write_candidates(id,tenant_id,binding_id,actor_id,credential_id,sensitivity,lineages,source_incarnations,status,created_at) VALUES($1,$2,$3,$4,$4,'normal','{}','{}','rejected',$5)")
        .bind(&candidate).bind(o.scope.tenant_id).bind(o.scope.binding_id).bind(o.scope.actor_id).bind(midnight-time::Duration::days(20)).execute(&o.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_write_reviews(id,candidate_id,actor_id,action,created_at) VALUES($1,$2,$3,'rejected',$4)")
        .bind(Uuid::new_v4()).bind(&candidate).bind(o.scope.actor_id).bind(midnight-time::Duration::hours(2)).execute(&o.pool).await.unwrap();
    for (revision, status) in [(1_i64, "active"), (2, "archived"), (3, "deleted")] {
        sqlx::query("INSERT INTO memory_item_versions(tenant_id,binding_id,id,lineage_id,revision,recorded_from,created_at,is_latest,status,sensitivity,applicability_key) VALUES($1,$2,$3,$4,$5,$6,$6,true,$7,'normal',$8)")
            .bind(o.scope.tenant_id).bind(o.scope.binding_id).bind(format!("mem_{}",Uuid::new_v4()))
            .bind(Uuid::new_v4()).bind(revision).bind(midnight-time::Duration::hours(3))
            .bind(status).bind(Uuid::new_v4()).execute(&o.pool).await.unwrap();
    }
    let (first, second) = tokio::join!(
        quality.snapshot_day(&o.scope, &o.fence, midnight),
        quality.snapshot_day(&o.scope, &o.fence, midnight)
    );
    first.unwrap();
    second.unwrap();
    let before: Value =
        sqlx::query_scalar("SELECT report FROM memory_scorecard_summaries WHERE binding_id=$1")
            .bind(o.scope.binding_id)
            .fetch_one(&o.pool)
            .await
            .unwrap();
    assert_eq!(before["weekly"]["rejections"]["value"], 1.0);
    assert_eq!(before["weekly"]["saves"]["value"], 1.0);
    assert_eq!(before["weekly"]["cleanup"]["value"], 2.0);
    // v5 summaries carry the poolable evidence an account score is built from.
    assert_eq!(
        before["definitions_version"],
        crate::memory::quality::scorecard::DEFINITIONS_VERSION
    );
    assert!(before["evidence"]["judged_7d"].is_object());
    assert!(before["injection_quality"]["coverage"].is_null());
    assert_eq!(
        before["day"],
        (midnight - time::Duration::days(1)).date().to_string()
    );
    sqlx::query("INSERT INTO memory_write_reviews(id,candidate_id,actor_id,action,created_at) VALUES($1,$2,$3,'rejected',$4)")
        .bind(Uuid::new_v4()).bind(candidate).bind(o.scope.actor_id).bind(midnight-time::Duration::hours(1)).execute(&o.pool).await.unwrap();
    quality
        .snapshot_day(&o.scope, &o.fence, midnight)
        .await
        .unwrap();
    let stored: Vec<Value> =
        sqlx::query_scalar("SELECT report FROM memory_scorecard_summaries WHERE binding_id=$1")
            .bind(o.scope.binding_id)
            .fetch_all(&o.pool)
            .await
            .unwrap();
    assert_eq!(stored, vec![before.clone()]);
    // An idle sibling has no stored summary. Its date must not hide an
    // active project's account score, and its project row remains visible.
    sibling(&o.authority, &o.scope, o.scope.actor_id, true).await;
    sqlx::query("INSERT INTO memory_recall_observations(id,binding_id,deadline_at,automatic) VALUES(gen_random_uuid(),$1,now(),false)")
        .bind(o.scope.binding_id).execute(&o.pool).await.unwrap();
    let (status, daily) = get(
        &o.authority,
        &o.ade,
        "/api/v1/memory/scorecard/daily-summary",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(daily["projects"].as_array().unwrap().len(), 2);
    assert_eq!(daily["summary"]["weekly"]["rejections"]["value"], 1.0);
    let dispatch = Dispatch {
        contract_version: ADAPTER_VERSION.into(),
        request_id: Uuid::new_v4(),
        scope: o.scope.clone(),
        fence: o.fence.clone(),
        method: "GET".into(),
        path: "/api/v1/memory/scorecard/report".into(),
        query: None,
        body: Value::Null,
        idempotency_key: None,
        expected_revision: None,
        stream_cursor: None,
    };
    let response = super::tests::request(
        &o.authority,
        "/api/v1/memory/ade/dispatch",
        &o.ade,
        json!(dispatch),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    // A newly observed project has unknown weekly totals, rather than zero.
    sqlx::query("UPDATE memory_facade_bindings SET registered_at=now() WHERE id=$1")
        .bind(o.scope.binding_id)
        .execute(&o.pool)
        .await
        .unwrap();
    let current = quality.report(&o.scope, &o.fence).await.unwrap();
    assert!(current["weekly"]["saves"]["value"].is_null());
    assert!(current["weekly"]["saves"]["reason"].is_string());
}

#[tokio::test]
async fn midnight_snapshot_is_independent_of_quality_ticks_and_retries_revoked_grants() {
    let (pool, _scratch) = crate::db::scratch::ScratchDatabase::migrated("scorecard").await;
    let o = super::ade_routes_tests::owner_with_pool(pool, "project").await;
    let now = time::OffsetDateTime::now_utc() - time::Duration::days(1);
    let midnight = now.date().with_time(time::Time::MIDNIGHT).assume_utc();
    sqlx::query("UPDATE memory_facade_bindings SET registered_at=$2 WHERE id=$1")
        .bind(o.scope.binding_id)
        .bind(midnight - time::Duration::days(3))
        .execute(&o.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_scorecard_schedule SET day=$2,next_at=$3 WHERE binding_id=$1")
        .bind(o.scope.binding_id)
        .bind((midnight - time::Duration::days(1)).date())
        .bind(midnight)
        .execute(&o.pool)
        .await
        .unwrap();
    // Not due before midnight, then ready five minutes into the next UTC day.
    assert_eq!(
        super::scorecard::snapshot_due_at(
            &o.authority.context,
            midnight - time::Duration::seconds(1)
        )
        .await
        .unwrap(),
        0
    );
    let observe =
        |at| {
            sqlx::query(
        "INSERT INTO memory_recall_observations(id,binding_id,created_at,deadline_at,automatic)
         VALUES(gen_random_uuid(),$1,$2,$2,false)"
    ).bind(o.scope.binding_id).bind(at).execute(&o.pool)
        };
    let sweep = midnight + time::Duration::minutes(5);
    observe(sweep - time::Duration::days(30) - time::Duration::seconds(1))
        .await
        .unwrap();
    assert_eq!(
        super::scorecard::snapshot_due_at(&o.authority.context, sweep)
            .await
            .unwrap(),
        0
    );
    sqlx::query("UPDATE memory_recall_observations SET created_at=$2 WHERE binding_id=$1")
        .bind(o.scope.binding_id)
        .bind(sweep - time::Duration::days(100))
        .execute(&o.pool)
        .await
        .unwrap();
    // This cursor falls inside the idle interval; a new lookup resumes the latest
    // complete day without replaying the missing month.
    sqlx::query("UPDATE memory_scorecard_schedule SET day=day-40 WHERE binding_id=$1")
        .bind(o.scope.binding_id)
        .execute(&o.pool)
        .await
        .unwrap();
    observe(sweep).await.unwrap();
    // General quality work is not due until tonight. No provider is configured.
    crate::memory::quality::Quality::new(o.authority.store.clone())
        .configure(&o.scope, &o.fence, true, 86400)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_quality_schedules SET next_at=$2 WHERE binding_id=$1")
        .bind(o.scope.binding_id)
        .bind(midnight + time::Duration::hours(23))
        .execute(&o.pool)
        .await
        .unwrap();
    assert_eq!(
        super::scorecard::snapshot_due_at(
            &o.authority.context,
            midnight + time::Duration::minutes(5)
        )
        .await
        .unwrap(),
        1
    );
    let (day, next, state): (time::Date, time::OffsetDateTime, String) = sqlx::query_as(
        "SELECT day,next_at,last_state FROM memory_scorecard_schedule WHERE binding_id=$1",
    )
    .bind(o.scope.binding_id)
    .fetch_one(&o.pool)
    .await
    .unwrap();
    assert_eq!(day, midnight.date());
    assert_eq!(next, midnight + time::Duration::days(1));
    assert_eq!(state, "completed");
    let saved: time::Date =
        sqlx::query_scalar("SELECT day FROM memory_scorecard_summaries WHERE binding_id=$1")
            .bind(o.scope.binding_id)
            .fetch_one(&o.pool)
            .await
            .unwrap();
    assert_eq!(saved, (midnight - time::Duration::days(1)).date());
    assert_eq!(
        super::scorecard::snapshot_due_at(
            &o.authority.context,
            midnight + time::Duration::minutes(5)
        )
        .await
        .unwrap(),
        0
    );
    // A revoked owner cannot authorize catch-up; failed rows retain the day.
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=now() WHERE binding_id=$1")
        .bind(o.scope.binding_id)
        .execute(&o.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_scorecard_schedule SET day=$2,next_at=$3 WHERE binding_id=$1")
        .bind(o.scope.binding_id)
        .bind((midnight - time::Duration::days(2)).date())
        .bind(midnight)
        .execute(&o.pool)
        .await
        .unwrap();
    assert_eq!(
        super::scorecard::snapshot_due_at(
            &o.authority.context,
            midnight + time::Duration::minutes(5)
        )
        .await
        .unwrap(),
        1
    );
    let (blocked, day): (String, time::Date) =
        sqlx::query_as("SELECT last_state,day FROM memory_scorecard_schedule WHERE binding_id=$1")
            .bind(o.scope.binding_id)
            .fetch_one(&o.pool)
            .await
            .unwrap();
    assert_eq!(blocked, "blocked_policy_or_unavailable");
    assert_eq!(day, (midnight - time::Duration::days(2)).date());
}

#[tokio::test]
async fn save_stall_fails_runtime_health_and_is_visible_in_health_and_scorecard() {
    let (pool, _scratch) = crate::db::scratch::ScratchDatabase::migrated("savehealth").await;
    let o = super::ade_routes_tests::owner_with_pool(pool, "project").await;
    let instance = Uuid::new_v4();
    crate::memory::jobs::startup::beat(&o.pool, instance)
        .await
        .unwrap();
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_learning_queue(id,binding_id,kind,subject,reference,expires_at,created_at) VALUES($1,$2,'memory.agent_write_judge','synthetic save','{}',now()+interval '1 day',now()-interval '6 minutes')")
        .bind(id).bind(o.scope.binding_id).execute(&o.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_background_accounts(tenant_id,provider,credential_revision,paused_until) VALUES($1,'fixture',0,now()+interval '1 hour')")
        .bind(o.scope.tenant_id).execute(&o.pool).await.unwrap();
    assert_eq!(
        super::runtime_health(State(o.authority.clone())).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    let health = crate::memory::health::Health::new(o.authority.store.clone())
        .health(&o.scope, &o.fence, true)
        .await
        .unwrap();
    assert_eq!(health["components"]["save_judging"]["status"], "stalled");
    assert!(health["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["code"] == "memory_save_judging_stalled"));
    let (status, report) = get(&o.authority, &o.ade, "/api/v1/memory/scorecard/report").await;
    assert_eq!(status, StatusCode::OK);
    assert!(report["summary"]["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|reason| reason
            .as_str()
            .is_some_and(|s| s.starts_with("Save judging: 1 waiting;"))));
    let judging = &report["projects"][0]["save_judging"];
    assert_eq!(judging["waiting_saves"], 1);
    assert_eq!(judging["slo_seconds"], 300);
    assert!(judging["oldest_waiting_save_seconds"].as_i64().unwrap() >= 360);
    assert!(judging["queue"]["ordinary_capacity"].is_number());
    assert_eq!(judging["account_pauses"][0]["provider"], "fixture");
    sqlx::query("UPDATE memory_learning_queue SET created_at=clock_timestamp() WHERE id=$1")
        .bind(id)
        .execute(&o.pool)
        .await
        .unwrap();
    assert_eq!(
        super::runtime_health(State(o.authority.clone())).await,
        StatusCode::NO_CONTENT
    );
    sqlx::query("DELETE FROM memory_learning_queue WHERE id=$1")
        .bind(id)
        .execute(&o.pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM memory_runtime_heartbeats WHERE instance_id=$1")
        .bind(instance)
        .execute(&o.pool)
        .await
        .unwrap();
}

/// One automatic delivery per verdict; `None` leaves the item unchecked.
async fn deliveries(
    pool: &sqlx::PgPool,
    s: &Scope,
    binding: Uuid,
    verdicts: &[(Option<&str>, usize)],
) {
    for (signal, n) in verdicts {
        for _ in 0..*n {
            let item = format!("mem_{}", Uuid::new_v4());
            let receipt = Uuid::new_v4();
            sqlx::query("INSERT INTO memory_item_versions(tenant_id,binding_id,id,lineage_id,revision,recorded_from,created_at,is_latest,status,sensitivity,applicability_key,payload) VALUES($1,$2,$3,$4,1,now()-interval '1 hour',now()-interval '1 hour',true,'active','normal',$5,'{\"title\":\"synthetic\"}')")
                .bind(s.tenant_id).bind(binding).bind(&item).bind(Uuid::new_v4()).bind(Uuid::new_v4()).execute(pool).await.unwrap();
            sqlx::query("INSERT INTO memory_retrieval_receipts(id,binding_id,actor_id,purpose,source_revision,selection,learning_allowed,hook,confirmed_at,emitted_positions,created_at) VALUES($1,$2,$3,'recall',1,jsonb_build_array(jsonb_build_object('id',$4::text,'revision',1)),true,true,now(),ARRAY[1],now()-interval '1 minute')")
                .bind(receipt).bind(binding).bind(s.actor_id).bind(&item).execute(pool).await.unwrap();
            if let Some(signal) = signal {
                let score = match *signal {
                    "positive" => 1.0,
                    "negative" => -1.0,
                    _ => 0.0,
                };
                sqlx::query("INSERT INTO memory_feedback(id,binding_id,tenant_id,receipt_id,item_id,item_revision,source,signal,score,actor_id) VALUES($1,$2,$3,$4,$5,1,'judged.v1',$6,$7,$8)")
                    .bind(Uuid::new_v4()).bind(binding).bind(s.tenant_id).bind(receipt).bind(&item).bind(signal).bind(score).bind(s.actor_id).execute(pool).await.unwrap();
            }
        }
    }
}

#[tokio::test]
async fn account_results_pool_projects_and_unchecked_items_are_not_failures() {
    let o = owner("project").await;
    let (sibling_binding, _) = sibling(&o.authority, &o.scope, o.scope.actor_id, true).await;
    // 30 and 20 decided verdicts: each below the 43 a ±1.5-point interval needs,
    // together above it. Can't-tell and unchecked items are counted, not scored.
    deliveries(
        &o.pool,
        &o.scope,
        o.scope.binding_id,
        &[
            (Some("positive"), 25),
            (Some("negative"), 5),
            (Some("unknown"), 20),
            (None, 10),
        ],
    )
    .await;
    deliveries(
        &o.pool,
        &o.scope,
        sibling_binding,
        &[
            (Some("positive"), 18),
            (Some("mixed"), 2),
            (Some("unknown"), 10),
        ],
    )
    .await;
    let (status, value) = get(&o.authority, &o.ade, "/api/v1/memory/scorecard/report").await;
    assert_eq!(status, StatusCode::OK, "{value}");
    let summary = &value["summary"];
    assert_eq!(summary["aggregation"], "pooled_counts");
    assert_eq!(summary["helping_evidence"]["judged"], 50.0);
    assert_eq!(summary["helping_evidence"]["cant_tell"], 30.0);
    let helping = summary["scores"]["helping"]["value"].as_f64().unwrap();
    assert!((helping - 8.8).abs() < 1e-9, "{summary}");
    let q = &summary["injection_quality"];
    assert_eq!(q["injected"], 90.0);
    assert_eq!(q["unchecked"], 10.0);
    assert!((q["coverage"].as_f64().unwrap() - 50.0 / 90.0).abs() < 1e-9);
    assert!((q["assessed_precision"].as_f64().unwrap() - 0.88).abs() < 1e-9);
    assert_eq!(summary["projects_helping"]["not_enough_yet"], 2);
    for project in value["projects"].as_array().unwrap() {
        assert!(project["scores"]["helping"]["value"].is_null());
        assert!(project["scores"]["helping"]["reason"]
            .as_str()
            .unwrap()
            .starts_with("Not enough yet:"));
        assert_eq!(
            project["definitions_version"],
            crate::memory::quality::scorecard::DEFINITIONS_VERSION
        );
    }
    let own = value["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["binding_id"] == json!(o.scope.binding_id))
        .unwrap();
    // 25 helped of 30 decided; the 10 unchecked and 20 can't-tell items are not misses.
    assert!(
        (own["injection_quality"]["assessed_precision"]
            .as_f64()
            .unwrap()
            - 25.0 / 30.0)
            .abs()
            < 1e-9
    );
    assert_eq!(own["injection_quality"]["checked"], 50.0);
    assert!(value["definitions_version"] == crate::memory::quality::scorecard::DEFINITIONS_VERSION);
}

#[tokio::test]
async fn automatic_delivery_alarm_and_quality_fields_fire_and_clear_without_judgments() {
    let o = owner("project").await;
    sqlx::query("INSERT INTO memory_retrieval_receipts(id,binding_id,actor_id,purpose,source_revision,selection,hook,created_at) SELECT gen_random_uuid(),$1,$2,'recall',1,'[]',true,now()-interval '1 hour' FROM generate_series(1,20)")
        .bind(o.scope.binding_id).bind(o.scope.actor_id).execute(&o.pool).await.unwrap();
    // Deliberate and held-out traffic cannot conceal a hook shutoff.
    sqlx::query("INSERT INTO memory_retrieval_receipts(id,binding_id,actor_id,purpose,source_revision,selection,hook,withheld) SELECT gen_random_uuid(),$1,$2,'recall',1,'[{\"id\":\"fixture\"}]',false,false FROM generate_series(1,30)")
        .bind(o.scope.binding_id).bind(o.scope.actor_id).execute(&o.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_retrieval_receipts(id,binding_id,actor_id,purpose,source_revision,selection,hook,withheld) SELECT gen_random_uuid(),$1,$2,'recall',1,'[{\"id\":\"fixture\"}]',true,true FROM generate_series(1,30)")
        .bind(o.scope.binding_id).bind(o.scope.actor_id).execute(&o.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_retrieval_receipts(id,binding_id,actor_id,purpose,source_revision,selection,hook) SELECT gen_random_uuid(),$1,$2,'recall_test',1,'[]',true FROM generate_series(1,30)")
        .bind(o.scope.binding_id).bind(o.scope.actor_id).execute(&o.pool).await.unwrap();
    let quality = crate::memory::quality::Quality::new(o.authority.store.clone());
    let alarm_active = |v: &Value| {
        v["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["code"] == "automatic_injection_near_zero" && a["active"] == true)
    };
    assert!(alarm_active(
        &quality.alarms(&o.scope, &o.fence).await.unwrap()
    ));
    let (_, report) = get(&o.authority, &o.ade, "/api/v1/memory/scorecard/report").await;
    assert_eq!(
        report["projects"][0]["automatic_health"]["injection_rate"],
        0.0
    );
    assert_eq!(
        report["projects"][0]["automatic_health"]["empty_share"],
        1.0
    );
    assert_eq!(report["projects"][0]["automatic_health"]["lookups"], 20);
    assert!(report["projects"][0]["scores"]["used"]["reason"]
        .as_str()
        .unwrap()
        .contains("nearly silent"));
    sqlx::query("UPDATE memory_retrieval_receipts SET selection='[{\"id\":\"fixture\"}]' WHERE id IN (SELECT id FROM memory_retrieval_receipts WHERE binding_id=$1 AND hook AND NOT withheld AND purpose='recall' LIMIT 2)")
        .bind(o.scope.binding_id).execute(&o.pool).await.unwrap();
    assert!(!alarm_active(
        &quality.alarms(&o.scope, &o.fence).await.unwrap()
    ));
    sqlx::query("UPDATE memory_retrieval_receipts SET created_at=now()-interval '25 hours' WHERE binding_id=$1 AND hook")
        .bind(o.scope.binding_id).execute(&o.pool).await.unwrap();
    let (_, report) = get(&o.authority, &o.ade, "/api/v1/memory/scorecard/report").await;
    assert!(report["projects"][0]["automatic_health"]["injection_rate"].is_null());
}

#[tokio::test]
async fn managed_cli_alarm_reports_stale_attempt_and_clears_on_failure_retry() {
    let o = owner("project").await;
    let quality = crate::memory::quality::Quality::new(o.authority.store.clone());
    let active = |v: &Value| {
        v["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["code"] == "managed_cli_check_stale" && a["active"] == true)
    };
    assert!(!active(&quality.alarms(&o.scope, &o.fence).await.unwrap()));
    sqlx::query("INSERT INTO memory_managed_clis(account_id,tool,state) VALUES($1,'codex',jsonb_build_object('checked',extract(epoch FROM now())::bigint-10801))")
        .bind(o.scope.tenant_id).execute(&o.pool).await.unwrap();
    assert!(active(&quality.alarms(&o.scope, &o.fence).await.unwrap()));
    // The independent worker sweep persists the alarm without a quality pulse.
    crate::memory::quality::Quality::refresh_managed_cli_alarms(&o.authority.context)
        .await
        .unwrap();
    let stored: bool = sqlx::query_scalar("SELECT active FROM memory_quality_alarms WHERE binding_id=$1 AND code='managed_cli_check_stale'")
        .bind(o.scope.binding_id).fetch_one(&o.pool).await.unwrap();
    assert!(stored);
    sqlx::query("UPDATE memory_managed_clis SET state=jsonb_build_object('checked',extract(epoch FROM now())::bigint,'reason','The official release source could not be reached.','refused',true) WHERE account_id=$1")
        .bind(o.scope.tenant_id).execute(&o.pool).await.unwrap();
    assert!(!active(&quality.alarms(&o.scope, &o.fence).await.unwrap()));
    crate::memory::quality::Quality::refresh_managed_cli_alarms(&o.authority.context)
        .await
        .unwrap();
    let stored: bool = sqlx::query_scalar("SELECT active FROM memory_quality_alarms WHERE binding_id=$1 AND code='managed_cli_check_stale'")
        .bind(o.scope.binding_id).fetch_one(&o.pool).await.unwrap();
    assert!(!stored);
}
