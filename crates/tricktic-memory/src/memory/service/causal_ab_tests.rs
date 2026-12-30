use super::ade_routes_tests::owner;
use super::*;

#[tokio::test]
async fn causal_ab_routes_admit_owner_configuration_and_reject_agents() {
    let o = owner("project").await;
    let (status, settings) = o
        .dispatch("GET", "/api/v1/memory/quality/causal-ab", None, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{settings}");
    assert_eq!(settings["enabled"], false);
    assert_eq!(settings["holdout_share"], 0.1);
    let (status, settings) = o
        .dispatch(
            "POST",
            "/api/v1/memory/quality/causal-ab",
            None,
            json!({"enabled":true}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{settings}");
    assert_eq!(settings["holdout_share"], 0.1);
    let (_, repeated) = o
        .dispatch(
            "POST",
            "/api/v1/memory/quality/causal-ab",
            None,
            json!({"enabled":true}),
        )
        .await;
    assert_eq!(settings["revision"], repeated["revision"]);
    assert_eq!(
        o.dispatch(
            "POST",
            "/api/v1/memory/quality/causal-ab",
            None,
            json!({"enabled":true,"holdout_share":"0.1"})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let (status, assignment) = o
        .dispatch(
            "POST",
            "/api/v1/memory/quality/causal-ab/session",
            None,
            json!({"session_id":Uuid::new_v4()}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{assignment}");
    assert!(assignment["holdout"].is_boolean());
    let agent = Uuid::new_v4();
    let mut scope = o.scope.clone();
    scope.actor_id = agent;
    scope.actor_kind = memory_protocol::memory::ActorKind::Agent;
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,token_hash,credential_id,capabilities,sensitivities,expires_at) VALUES($1,$2,$3,'agent',$6,$1,$4,$5,now()+interval '1 hour')")
        .bind(Uuid::new_v4()).bind(scope.binding_id).bind(agent).bind(&scope.capabilities).bind(&scope.sensitivities).bind(agent.to_string()).execute(&o.pool).await.unwrap();
    let quality = crate::memory::quality::Quality::new(o.authority.store.clone());
    assert!(matches!(
        quality.causal_ab_settings(&scope, &o.fence, None).await,
        Err(crate::memory::store::items::Error::Denied)
    ));
    assert!(matches!(
        quality
            .causal_ab_configuration(&scope, &o.fence, Some((true, 0.1)), true)
            .await,
        Err(crate::memory::store::items::Error::Denied)
    ));
    assert!(matches!(
        quality
            .causal_ab_settings(&scope, &o.fence, Some((true, 0.1)))
            .await,
        Err(crate::memory::store::items::Error::Denied)
    ));
}

#[tokio::test]
async fn account_default_only_applies_to_later_projects_and_is_account_isolated() {
    let o = owner("global_user").await;
    let quality = crate::memory::quality::Quality::new(o.authority.store.clone());
    let before = quality
        .causal_ab_settings(&o.scope, &o.fence, None)
        .await
        .unwrap();
    assert_eq!(before["account_default"]["enabled"], false);
    let (status, configured) = o
        .dispatch(
            "POST",
            "/api/v1/memory/quality/causal-ab",
            None,
            json!({"enabled":true,"holdout_share":0.25,"account_default":true}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{configured}");
    assert_eq!(configured["account_default"]["enabled"], true);
    let (_, repeated) = o
        .dispatch(
            "POST",
            "/api/v1/memory/quality/causal-ab",
            None,
            json!({"enabled":true,"holdout_share":0.25,"account_default":true}),
        )
        .await;
    assert_eq!(
        repeated["account_default"]["revision"],
        configured["account_default"]["revision"]
    );
    let binding = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,'project','later-project')")
        .bind(binding).bind(o.scope.tenant_id).bind(Uuid::new_v4()).execute(&o.pool).await.unwrap();
    let settings: (bool, f64) = sqlx::query_as(
        "SELECT enabled,holdout_share FROM memory_causal_ab_settings WHERE binding_id=$1",
    )
    .bind(binding)
    .fetch_one(&o.pool)
    .await
    .unwrap();
    assert_eq!(settings, (true, 0.25));
    let (status, _) = o
        .dispatch(
            "POST",
            "/api/v1/memory/quality/causal-ab",
            None,
            json!({"enabled":false,"holdout_share":0.1,"account_default":true}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let unchanged: (bool, f64) = sqlx::query_as(
        "SELECT enabled,holdout_share FROM memory_causal_ab_settings WHERE binding_id=$1",
    )
    .bind(binding)
    .fetch_one(&o.pool)
    .await
    .unwrap();
    assert_eq!(unchanged, settings);
    let (status, _) = o.dispatch("POST", "/api/v1/memory/quality/causal-ab", None,
        json!({"enabled":true,"holdout_share":0.2,"account_default":true,"tenant_id":Uuid::new_v4()})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let other = owner("project").await;
    assert_eq!(
        other
            .dispatch("GET", "/api/v1/memory/quality/causal-ab", None, Value::Null)
            .await
            .1["account_default"]["enabled"],
        false
    );
}

#[tokio::test]
async fn automatic_near_empty_memory_arm_is_flagged_even_without_effort_data() {
    let o = owner("project").await;
    let quality = crate::memory::quality::Quality::new(o.authority.store.clone());
    quality
        .causal_ab_settings(&o.scope, &o.fence, Some((true, 0.1)))
        .await
        .unwrap();
    let session = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_causal_ab_sessions(binding_id,actor_id,session_id,revision,enrolled,holdout,assigned_at) SELECT $1,$2,$3,revision,true,false,now()-interval '2 hours' FROM memory_causal_ab_settings WHERE binding_id=$1")
        .bind(o.scope.binding_id).bind(o.scope.actor_id).bind(session).execute(&o.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_retrieval_receipts(id,binding_id,actor_id,purpose,source_revision,selection,hook,confirmed_at,emitted_positions,session_id,created_at) SELECT gen_random_uuid(),$1,$2,'recall',1,'[]',true,now(),'{}',$3,now()-interval '1 hour' FROM generate_series(1,20)")
        .bind(o.scope.binding_id).bind(o.scope.actor_id).bind(session).execute(&o.pool).await.unwrap();
    let end = time::OffsetDateTime::now_utc();
    let report = quality
        .causal_ab_day(&o.scope, &o.fence, end)
        .await
        .unwrap();
    assert_eq!(report["conclusion"], "near_empty_injection");
    assert_eq!(report["injection_health"]["lookups"], 20);
    assert_eq!(report["injection_health"]["injection_rate"], 0.0);
    assert_eq!(report["status"], "insufficient_data");
    sqlx::query("UPDATE memory_retrieval_receipts SET emitted_positions=ARRAY[1],selection='[{\"id\":\"fixture\"}]' WHERE binding_id=$1")
        .bind(o.scope.binding_id).execute(&o.pool).await.unwrap();
    let report = quality
        .causal_ab_day(&o.scope, &o.fence, end)
        .await
        .unwrap();
    assert_eq!(report["injection_health"]["near_empty"], false);
    assert_ne!(report["conclusion"], "near_empty_injection");
}

/// EX-95: an agent principal on the owner's binding, resolved from a real
/// grant exactly as the service resolves one.
async fn agent(o: &super::ade_routes_tests::Owner) -> memory_protocol::memory::Scope {
    let (agent, grant) = (Uuid::new_v4(), Uuid::new_v4());
    let capabilities = vec!["recall".to_owned(), "remember".to_owned()];
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,token_hash,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'agent',$6,$1,$4,$5,false,now()+interval '1 hour')")
        .bind(grant).bind(o.scope.binding_id).bind(agent).bind(&capabilities).bind(&o.scope.sensitivities).bind(agent.to_string()).execute(&o.pool).await.unwrap();
    let (scope, fence) = o.authority.grant_principal(grant).await.unwrap();
    assert_eq!(fence, o.fence);
    assert_eq!(scope.actor_kind, memory_protocol::memory::ActorKind::Agent);
    scope
}

fn outcome(
    task: Uuid,
    kind: &str,
    value: &str,
    source: &str,
) -> crate::memory::quality::causal_ab::Outcome {
    serde_json::from_value(json!({"task_key":task,"kind":kind,"value":value,"source":source}))
        .unwrap()
}

#[tokio::test]
async fn causal_ab_outcomes_are_idempotent_authorized_and_stored_only_when_enabled() {
    let o = owner("project").await;
    let quality = crate::memory::quality::Quality::new(o.authority.store.clone());
    let path = "/api/v1/memory/quality/causal-ab/outcomes";
    let task = Uuid::new_v4();
    let body = json!({"task_key":task,"task_kind":"board_unit","kind":"completion","value":"pass","source":"ci","idempotency_key":"ci-run-1"});
    // Default off: accepted for compatibility, nothing stored.
    let (status, reply) = o.dispatch("POST", path, None, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["accepted"], false);
    assert_eq!(reply["reason"], "experiment_disabled");
    let rows = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM memory_causal_ab_outcomes WHERE binding_id=$1",
        )
        .bind(o.scope.binding_id)
        .fetch_one(&o.pool)
        .await
        .unwrap()
    };
    assert_eq!(rows().await, 0);
    quality
        .causal_ab_settings(&o.scope, &o.fence, Some((true, 0.1)))
        .await
        .unwrap();
    let (status, first) = o.dispatch("POST", path, None, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["contract_version"], "memory.causal-ab-outcomes/v1");
    assert_eq!(
        (first["accepted"].clone(), first["replayed"].clone()),
        (json!(true), json!(false))
    );
    let (_, again) = o.dispatch("POST", path, None, body.clone()).await;
    assert_eq!(again["replayed"], true);
    assert_eq!(again["id"], first["id"]);
    let mut changed = body.clone();
    changed["value"] = json!("fail");
    assert_eq!(
        o.dispatch("POST", path, None, changed).await.0,
        StatusCode::CONFLICT
    );
    for bad in [
        json!({"task_key":task,"kind":"speed","value":"pass","source":"ci"}),
        json!({"task_key":task,"kind":"completion","value":"maybe","source":"ci"}),
        json!({"task_key":"EX-95","kind":"completion","value":"pass","source":"ci"}),
        json!({"task_key":task,"kind":"completion","value":"pass","source":"ci","task_title":"private"}),
        json!({"task_key":task,"kind":"completion","value":"pass","source":"ci","observed_at":"2999-01-01T00:00:00Z"}),
    ] {
        assert_eq!(
            o.dispatch("POST", path, None, bad).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(rows().await, 1);
    // Agents report client/CI outcomes, only for their own sessions.
    let scope = agent(&o).await;
    assert!(matches!(
        quality
            .causal_ab_outcome(
                &scope,
                &o.fence,
                &outcome(task, "correctness", "pass", "owner"),
                "agent-1"
            )
            .await,
        Err(crate::memory::store::items::Error::Denied)
    ));
    let reply = quality
        .causal_ab_outcome(
            &scope,
            &o.fence,
            &outcome(task, "correctness", "pass", "client"),
            "agent-1",
        )
        .await
        .unwrap();
    assert_eq!(reply["accepted"], true);
    let owner_session = Uuid::new_v4();
    quality
        .causal_ab_session(&o.scope, &o.fence, owner_session)
        .await
        .unwrap();
    let mut foreign = outcome(task, "rework", "pass", "client");
    foreign.session_id = Some(owner_session);
    assert!(matches!(
        quality
            .causal_ab_outcome(&scope, &o.fence, &foreign, "agent-2")
            .await,
        Err(crate::memory::store::items::Error::Invalid)
    ));
    assert!(quality
        .causal_ab_outcome(&o.scope, &o.fence, &foreign, "owner-2")
        .await
        .is_ok());
    assert_eq!(rows().await, 3);
    // Only the hashed key, enumerated states and timestamps are stored.
    let stored: Vec<(Uuid, String, String, String)> = sqlx::query_as("SELECT task_key,kind,value,source FROM memory_causal_ab_outcomes WHERE binding_id=$1 ORDER BY recorded_at")
        .bind(o.scope.binding_id).fetch_all(&o.pool).await.unwrap();
    assert_eq!(
        stored[0],
        (task, "completion".into(), "pass".into(), "ci".into())
    );
}

#[tokio::test]
async fn causal_ab_task_clusters_reach_the_daily_report_and_erasure_removes_them() {
    use memory_protocol::memory::capture::Handoff;
    let o = owner("project").await;
    let quality = crate::memory::quality::Quality::new(o.authority.store.clone());
    quality
        .causal_ab_settings(&o.scope, &o.fence, Some((true, 0.1)))
        .await
        .unwrap();
    let mut sessions: Vec<(Uuid, Uuid, Uuid)> = Vec::new();
    for n in 0..65usize {
        let session = Uuid::new_v4();
        let source = Uuid::new_v4();
        quality
            .causal_ab_session(&o.scope, &o.fence, session)
            .await
            .unwrap();
        sqlx::query("UPDATE memory_causal_ab_sessions SET holdout=$4 WHERE binding_id=$1 AND actor_id=$2 AND session_id=$3")
            .bind(o.scope.binding_id).bind(o.scope.actor_id).bind(session).bind(n < 32).execute(&o.pool).await.unwrap();
        sqlx::query("INSERT INTO memory_capture_sources(id,binding_id,actor_id,session_id,host_id,workspace_id,repository_id,observation,agent,incarnation,lineage) VALUES($1,$2,$3,$4,$1,$1,$5,'{}','codex',$1,$1)")
            .bind(source).bind(o.scope.binding_id).bind(o.scope.actor_id).bind(session).bind(o.scope.repository_id).execute(&o.pool).await.unwrap();
        // Session 64 resumes task 0 in the other arm: a contaminated task.
        let task = if n == 64 {
            sessions[0].2
        } else {
            Uuid::new_v4()
        };
        let h = Handoff {
            version: 1,
            source_id: source,
            admission_id: Uuid::new_v4(),
            generation: Uuid::new_v4(),
            start: 0,
            end: 1,
            phase: "final".into(),
            summary: "Synthetic private content that must never be copied".into(),
            files_touched: vec![],
            commands_run: vec![],
            usage: json!({"usage_total":if n<32 {100} else {70}}),
            effort: json!({"explore_calls":5,"measurement":"cumulative","complete":true,"task_key":task.to_string(),"task_kind":"board_unit"}),
        };
        let mut a = o
            .authority
            .store
            .access(&o.scope, &o.fence, "recall", false)
            .await
            .unwrap();
        crate::memory::quality::causal_ab::effort(&mut a, session, &h)
            .await
            .unwrap();
        // A raw identifier instead of a hashed key is ignored, not stored.
        let mut raw = h.clone();
        raw.end = 2;
        raw.effort["task_key"] = json!("EX-95");
        crate::memory::quality::causal_ab::effort(&mut a, session, &raw)
            .await
            .unwrap();
        a.commit().await.unwrap();
        sessions.push((session, source, task));
    }
    let tasks: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_causal_ab_tasks WHERE binding_id=$1")
            .bind(o.scope.binding_id)
            .fetch_one(&o.pool)
            .await
            .unwrap();
    assert_eq!(tasks, 65);
    let observed = time::OffsetDateTime::now_utc() - time::Duration::days(8);
    for (n, (session, _, task)) in sessions.iter().take(64).enumerate() {
        for kind in ["completion", "correctness"] {
            let mut report = outcome(*task, kind, "pass", "ci");
            report.observed_at = Some(observed);
            report.session_id = (n == 1).then_some(*session);
            quality
                .causal_ab_outcome(&o.scope, &o.fence, &report, &format!("ci-{n}-{kind}"))
                .await
                .unwrap();
        }
    }
    let end = time::OffsetDateTime::now_utc() + time::Duration::seconds(2);
    let report = quality
        .causal_ab_day(&o.scope, &o.fence, end)
        .await
        .unwrap();
    // Existing session-level fields keep their meaning.
    assert_eq!(report["conclusion"], "savings", "{report}");
    assert_eq!(
        report["tokens"]["sample_sizes"],
        json!({"holdout":32,"memory":33})
    );
    let outcomes = &report["outcomes"];
    assert_eq!(
        outcomes["outcomes_contract"],
        "memory.causal-ab-outcomes/v1"
    );
    assert_eq!(outcomes["clusters"]["holdout"], 32);
    assert_eq!(outcomes["clusters"]["memory"], 32);
    assert_eq!(outcomes["clusters"]["task_clusters"], 64);
    assert_eq!(outcomes["contamination"]["task_clusters_in_both_arms"], 1);
    assert_eq!(
        outcomes["effort"]["tokens"]["sample_sizes"],
        json!({"holdout":32,"memory":32})
    );
    assert_eq!(outcomes["outcomes"]["completion"]["holdout"]["pass"], 32);
    assert_eq!(outcomes["outcomes"]["rework"]["memory"]["derived"], 32);
    assert_eq!(outcomes["strata"]["board_unit"]["holdout"]["sessions"], 33);
    // 32 perfect tasks per arm cannot show non-inferiority at 5 points.
    assert_eq!(
        outcomes["outcomes"]["completion"]["conclusion"],
        "inconclusive"
    );
    assert_eq!(outcomes["benefit"], "not_established");
    assert!(outcomes["benefit_reasons"]
        .as_array()
        .unwrap()
        .contains(&json!("fewer_tokens_only")));
    let stored: Value = sqlx::query_scalar("SELECT report FROM memory_quality_runs WHERE binding_id=$1 AND kind='causal_ab' AND day=$2")
        .bind(o.scope.binding_id).bind(end.date()).fetch_one(&o.pool).await.unwrap();
    assert_eq!(stored["outcomes"]["benefit"], "not_established");
    assert!(!stored.to_string().contains("Synthetic private content"));
    // Assignment is unchanged by task and outcome evidence on resume.
    for (n, expected) in [(0usize, true), (40, false)] {
        assert_eq!(
            quality
                .causal_ab_session(&o.scope, &o.fence, sessions[n].0)
                .await
                .unwrap()["holdout"],
            expected
        );
    }
    let count = |sql: &'static str, task: Uuid| {
        let pool = o.pool.clone();
        let binding = o.scope.binding_id;
        async move {
            sqlx::query_scalar::<_, i64>(sql)
                .bind(binding)
                .bind(task)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    let outcomes_for =
        "SELECT count(*) FROM memory_causal_ab_outcomes WHERE binding_id=$1 AND task_key=$2";
    let tasks_for =
        "SELECT count(*) FROM memory_causal_ab_tasks WHERE binding_id=$1 AND task_key=$2";
    let erase = |source: Uuid| {
        let pool = o.pool.clone();
        async move {
            sqlx::query("UPDATE memory_capture_sources SET erased=true WHERE id=$1")
                .bind(source)
                .execute(&pool)
                .await
                .unwrap();
        }
    };
    // Task 0 keeps its outcomes while session 64 still works on it.
    erase(sessions[0].1).await;
    assert_eq!(count(tasks_for, sessions[0].2).await, 1);
    assert_eq!(count(outcomes_for, sessions[0].2).await, 2);
    erase(sessions[64].1).await;
    assert_eq!(count(tasks_for, sessions[0].2).await, 0);
    assert_eq!(count(outcomes_for, sessions[0].2).await, 0);
    // Session-attached outcomes go with their session.
    erase(sessions[1].1).await;
    assert_eq!(count(outcomes_for, sessions[1].2).await, 0);
    assert_eq!(count(outcomes_for, sessions[2].2).await, 2);
}
