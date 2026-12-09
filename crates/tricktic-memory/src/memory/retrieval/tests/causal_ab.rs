use super::*;
use crate::memory::quality::Quality;

#[tokio::test]
async fn holdout_is_stable_default_off_and_deliberate_recall_remains_available() {
    let f = fixture().await;
    let quality = Quality::new(f.store.clone());
    let settings = quality
        .causal_ab_settings(&f.scope, &f.fence, None)
        .await
        .unwrap();
    assert_eq!(settings["enabled"], false);
    assert_eq!(settings["holdout_share"], 0.1);
    let old = Uuid::new_v4();
    assert_eq!(
        quality
            .causal_ab_session(&f.scope, &f.fence, old)
            .await
            .unwrap()["holdout"],
        false
    );
    quality
        .causal_ab_settings(&f.scope, &f.fence, Some((true, 0.5)))
        .await
        .unwrap();
    assert_eq!(
        quality
            .causal_ab_session(&f.scope, &f.fence, old)
            .await
            .unwrap()["holdout"],
        false
    );
    let mut holdout = None;
    let mut control = None;
    for _ in 0..100 {
        let id = Uuid::new_v4();
        let arm = quality
            .causal_ab_session(&f.scope, &f.fence, id)
            .await
            .unwrap()["holdout"]
            == true;
        if arm {
            holdout = Some(id);
        } else {
            control = Some(id);
        }
        if holdout.is_some() && control.is_some() {
            break;
        }
    }
    let id = holdout.expect("100 fair draws should include a holdout");
    for _ in 0..3 {
        let mut q = query();
        q.session_id = Some(id);
        let reply = f
            .retrieval
            .recall(&f.scope, &f.fence, q.clone(), true)
            .await
            .unwrap();
        assert_eq!(reply["empty_reason"], "causal_ab_holdout");
        assert_eq!(reply["items"], json!([]));
        assert_eq!(
            quality
                .causal_ab_session(&f.scope, &f.fence, id)
                .await
                .unwrap()["holdout"],
            true
        );
        let deliberate = f
            .retrieval
            .recall(&f.scope, &f.fence, q, false)
            .await
            .unwrap();
        assert_eq!(deliberate["items"].as_array().unwrap().len(), 1);
    }
    let mut q = query();
    q.session_id = control;
    assert_eq!(
        f.retrieval
            .recall(&f.scope, &f.fence, q, true)
            .await
            .unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    quality
        .causal_ab_settings(&f.scope, &f.fence, Some((false, 0.5)))
        .await
        .unwrap();
    let mut q = query();
    q.session_id = Some(id);
    assert_eq!(
        f.retrieval
            .recall(&f.scope, &f.fence, q, true)
            .await
            .unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(quality
        .causal_ab_settings(&f.scope, &f.fence, Some((true, 0.0)))
        .await
        .is_err());
    assert!(quality
        .causal_ab_settings(&f.scope, &f.fence, Some((true, f64::NAN)))
        .await
        .is_err());
}

#[tokio::test]
async fn numeric_effort_is_idempotent_and_daily_run_reaches_scorecard() {
    use memory_protocol::memory::capture::Handoff;
    // The scheduler leases across all bindings in this memory home.
    let (pool, _scratch) = crate::db::scratch::ScratchDatabase::migrated("holdoutdue").await;
    let f = empty_fixture_with_pool(pool).await;
    import(&f, vec![version(f.record.clone())]).await.unwrap();
    let quality = Quality::new(f.store.clone());
    quality
        .causal_ab_settings(&f.scope, &f.fence, Some((true, 0.1)))
        .await
        .unwrap();
    let end = time::OffsetDateTime::now_utc() + time::Duration::seconds(2);
    let empty = quality
        .causal_ab_day(&f.scope, &f.fence, end)
        .await
        .unwrap();
    assert_eq!(empty["conclusion"], "insufficient_data");
    let context = crate::memory::runtime_authority::RuntimeAuthority::owned_fixture(f.pool.clone());
    let schedule = || async {
        sqlx::query_as::<_, (String, i64)>(
            "SELECT last_state,generation FROM memory_causal_ab_settings WHERE binding_id=$1",
        )
        .bind(f.scope.binding_id)
        .fetch_one(&f.pool)
        .await
        .unwrap()
    };
    Quality::run_due(&context).await.unwrap();
    assert_eq!(schedule().await, ("pending".into(), 0));
    f.retrieval
        .recall(&f.scope, &f.fence, query(), false)
        .await
        .unwrap();
    Quality::run_due(&context).await.unwrap();
    let completed = schedule().await;
    assert_eq!(completed, ("completed".into(), 1));
    Quality::run_due(&context).await.unwrap();
    assert_eq!(schedule().await, completed);
    let mut resumed = None;
    for n in 0..60 {
        let session = Uuid::new_v4();
        let source = Uuid::new_v4();
        quality
            .causal_ab_session(&f.scope, &f.fence, session)
            .await
            .unwrap();
        sqlx::query("UPDATE memory_causal_ab_sessions SET holdout=$4 WHERE binding_id=$1 AND actor_id=$2 AND session_id=$3")
            .bind(f.scope.binding_id).bind(f.scope.actor_id).bind(session).bind(n<30).execute(&f.pool).await.unwrap();
        sqlx::query("INSERT INTO memory_capture_sources(id,binding_id,actor_id,session_id,host_id,workspace_id,repository_id,observation,agent,incarnation,lineage) VALUES($1,$2,$3,$4,$1,$1,$5,'{}','codex',$1,$1)")
            .bind(source).bind(f.scope.binding_id).bind(f.scope.actor_id).bind(session).bind(f.scope.repository_id).execute(&f.pool).await.unwrap();
        let mut h = Handoff {
            version: 1,
            source_id: source,
            admission_id: Uuid::new_v4(),
            generation: Uuid::new_v4(),
            start: 0,
            end: 1,
            phase: "checkpoint".into(),
            summary: "Synthetic private content that must never be copied".into(),
            files_touched: vec![],
            commands_run: vec![],
            usage: json!({"usage_total":if n<30 {100} else {70},"unknown":"private"}),
            effort: json!({"explore_calls":if n<30 {20} else {14},"measurement":"cumulative","complete":true}),
        };
        for phase in ["checkpoint", "final", "final"] {
            h.phase = phase.into();
            let mut a = f
                .store
                .access(&f.scope, &f.fence, "recall", false)
                .await
                .unwrap();
            crate::memory::quality::causal_ab::effort(&mut a, session, &h)
                .await
                .unwrap();
            a.commit().await.unwrap();
        }
        if n == 59 {
            resumed = Some((session, h));
        }
    }
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_causal_ab_effort WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(count, 60);
    let end = time::OffsetDateTime::now_utc() + time::Duration::seconds(2);
    let report = quality
        .causal_ab_day(&f.scope, &f.fence, end)
        .await
        .unwrap();
    assert_eq!(report["conclusion"], "savings");
    assert!((report["token_savings_ratio"].as_f64().unwrap() - 0.3).abs() < 1e-9);
    assert_eq!(
        report["tokens"]["sample_sizes"],
        json!({"holdout":30,"memory":30})
    );
    let inputs: Value = sqlx::query_scalar(include_str!("../../quality/inputs.sql"))
        .bind(f.scope.binding_id)
        .bind(end - time::Duration::days(1))
        .bind(end)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(inputs["live_quality"]["causal_ab"]["conclusion"], "savings");
    assert!(
        crate::memory::quality::scorecard::scores(&inputs)["causal_score"]
            .as_f64()
            .unwrap()
            > 9.9
    );
    let (session, mut h) = resumed.unwrap();
    h.end = 2;
    h.phase = "checkpoint".into();
    let mut a = f
        .store
        .access(&f.scope, &f.fence, "recall", false)
        .await
        .unwrap();
    crate::memory::quality::causal_ab::effort(&mut a, session, &h)
        .await
        .unwrap();
    a.commit().await.unwrap();
    let end = time::OffsetDateTime::now_utc() + time::Duration::seconds(2);
    let report = quality
        .causal_ab_day(&f.scope, &f.fence, end)
        .await
        .unwrap();
    assert_eq!(report["conclusion"], "insufficient_data");
    assert_eq!(report["tokens"]["sample_sizes"]["memory"], 29);
    let mut inputs = inputs;
    inputs["live_quality"]["causal_ab"] = report;
    assert!(crate::memory::quality::scorecard::scores(&inputs)["causal_score"].is_null());
    sqlx::query("UPDATE memory_capture_sources SET erased=true WHERE id=$1")
        .bind(h.source_id)
        .execute(&f.pool)
        .await
        .unwrap();
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_causal_ab_effort WHERE source_id=$1")
            .bind(h.source_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
}
