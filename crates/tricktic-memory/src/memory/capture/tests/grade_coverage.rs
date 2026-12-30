//! EX-300: a grade that no longer counts frees its memory for a new one, and
//! two sessions never ask for the same grade at once.
use super::*;

/// Another project of the same owner and agent, with its own session.
async fn next_project(f: &mut Fixture) {
    let (binding, repository) = (Uuid::new_v4(), Uuid::new_v4());
    f.scope.binding_id = binding;
    f.scope.repository_id = Some(repository);
    f.scope.upstream_project_id = "fixture-project-2".into();
    f.observation.id = Uuid::new_v4();
    f.observation.repository_id = repository;
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,'project',$4)")
        .bind(binding).bind(f.scope.tenant_id).bind(repository).bind(&f.scope.upstream_project_id).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$4,$5,$6,false,now()+interval '1 hour')")
        .bind(Uuid::new_v4()).bind(binding).bind(f.scope.actor_id).bind(Uuid::new_v4()).bind(&f.scope.capabilities).bind(&f.scope.sensitivities).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode) VALUES($1,true,ARRAY[1,1,1],1,true,'learn')")
        .bind(binding).execute(&f.pool).await.unwrap();
    next_session(f).await;
}
async fn final_request(f: &Fixture) -> (Scope, Handoff) {
    let mut handoff = f.handoff().await;
    handoff.phase = "final".into();
    (f.scope.clone(), handoff)
}
/// Both handoffs have read what is due and wait for the global memory's lock.
async fn both_waiting(pool: &PgPool) {
    for _ in 0..12_000 {
        let waiting: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock'")
            .fetch_one(pool).await.unwrap();
        if waiting == 2 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the two handoffs never met at the global memory");
}

#[tokio::test]
async fn projects_finishing_together_queue_one_grade_for_a_global_memory() {
    for (regrade_after, expected) in [("7 days", 1), ("0", 2)] {
        let mut f = fixture().await;
        sqlx::query("UPDATE memory_usefulness_grading SET regrade_after=$1::text::interval")
            .bind(regrade_after)
            .execute(&f.pool)
            .await
            .unwrap();
        let (g, record) = global(&f).await;
        host_lookup(&f, &g, session(&f).await, Uuid::new_v4()).await;
        let (first_scope, first) = final_request(&f).await;
        next_project(&mut f).await;
        host_lookup(&f, &g, session(&f).await, Uuid::new_v4()).await;
        let (second_scope, second) = final_request(&f).await;
        let mut hold = f.pool.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM memory_item_store_state WHERE binding_id=$1 FOR UPDATE")
            .bind(g.binding_id)
            .execute(&mut *hold)
            .await
            .unwrap();
        let (a, b, ()) = tokio::join!(
            f.capture.handoff(&first_scope, &f.fence, first),
            f.capture.handoff(&second_scope, &f.fence, second),
            async {
                both_waiting(&f.pool).await;
                hold.commit().await.unwrap();
            }
        );
        a.unwrap();
        b.unwrap();
        assert_eq!(queued(&f, &record.id).await, expected, "{regrade_after}");
        // A linked delivery is only observed together with its grade.
        let observed: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM memory_feedback WHERE source='implicit.v2' AND item_id=$1",
        )
        .bind(&record.id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        assert_eq!(observed, expected, "{regrade_after}");
    }
}

async fn erase(f: &Fixture, lineage: Uuid) {
    sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id) VALUES($1,$2,$3,1,$4)")
        .bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(Uuid::new_v4()).bind(lineage).execute(&f.pool).await.unwrap();
}
/// Withdraws the project session that a grade came from.
async fn withdraw(f: &Fixture, how: &str) {
    if how == "excluded" {
        sqlx::query("UPDATE memory_capture_sources SET excluded=true WHERE id=$1")
            .bind(f.source)
            .execute(&f.pool)
            .await
            .unwrap();
    } else {
        let lineage = sqlx::query_scalar("SELECT lineage FROM memory_capture_sources WHERE id=$1")
            .bind(f.source)
            .fetch_one(&f.pool)
            .await
            .unwrap();
        erase(f, lineage).await;
    }
}

#[tokio::test]
async fn a_withdrawn_grade_no_longer_covers_its_memory() {
    for how in ["excluded", "erased"] {
        let mut f = fixture().await;
        let (g, record) = global(&f).await;
        host_lookup(&f, &g, session(&f).await, Uuid::new_v4()).await;
        final_handoff(&f).await;
        let worker = worker(&f, UsefulnessJudge::new(0)).await;
        assert_eq!(worker.dispatch_learning().await.unwrap(), 1);
        assert!(worker.run_one().await.unwrap());
        assert_eq!(eligible_grades(&f, &record.id).await, 1);
        withdraw(&f, how).await;
        assert_eq!(eligible_grades(&f, &record.id).await, 0, "{how}");
        next_project(&mut f).await;
        host_lookup(&f, &g, session(&f).await, Uuid::new_v4()).await;
        final_handoff(&f).await;
        assert_eq!(queued(&f, &record.id).await, 2, "{how}");
    }
}

#[tokio::test]
async fn withdrawing_a_linked_grade_drops_the_cached_global_ranking() {
    for how in ["excluded", "erased", "project receipt"] {
        let f = fixture().await;
        let project = import_memory(&f).await;
        let (g, record) = global(&f).await;
        host_lookup(&f, &g, session(&f).await, Uuid::new_v4()).await;
        final_handoff(&f).await;
        let worker = worker(&f, UsefulnessJudge::new(0)).await;
        assert_eq!(worker.dispatch_learning().await.unwrap(), 2);
        assert!(worker.run_one().await.unwrap());
        assert!(worker.run_one().await.unwrap());
        assert_eq!(eligible_grades(&f, &record.id).await, 1);
        lookup(&f, &g, Uuid::new_v4()).await;
        let (before, cached) = ranking(&f, &g).await;
        assert!(cached > 0);
        if how == "project receipt" {
            // Erasing a memory of the project half invalidates the receipt that
            // carries the link, and with it the global grade.
            erase(&f, project.lineage_id).await;
        } else {
            withdraw(&f, how).await;
        }
        assert_eq!(eligible_grades(&f, &record.id).await, 0, "{how}");
        let (after, cached) = ranking(&f, &g).await;
        assert_eq!(cached, 0, "{how}");
        assert!(after > before, "{how}");
    }
}

/// The global snapshot revision and the number of cached global rankings.
async fn ranking(f: &Fixture, g: &Scope) -> (i64, i64) {
    sqlx::query_as("SELECT s.snapshot_revision,(SELECT count(*) FROM memory_retrieval_cache c WHERE c.binding_id=s.binding_id) FROM memory_item_store_state s WHERE s.binding_id=$1")
        .bind(g.binding_id)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}
/// Another incarnation of the fixture's project session.
async fn register_again(f: &Fixture, excluded: bool, internal: bool) {
    f.capture
        .register_attested(
            &f.scope,
            &f.fence,
            AttestedSource {
                session_id: session(f).await,
                observation: f.observation.clone(),
                agent: "codex".into(),
                client_version: VERSION,
                run_id: None,
                incarnation: Uuid::new_v4(),
                lineage: Uuid::new_v4(),
                excluded,
                internal,
            },
        )
        .await
        .unwrap();
}
async fn restrict(f: &Fixture, excluded: bool) {
    sqlx::query("UPDATE memory_capture_sources SET excluded=$2 WHERE id=$1")
        .bind(f.source)
        .bind(excluded)
        .execute(&f.pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_restricted_registration_or_a_lifted_exclusion_drops_the_cached_global_ranking() {
    let f = fixture().await;
    let (g, record) = global(&f).await;
    host_lookup(&f, &g, session(&f).await, Uuid::new_v4()).await;
    final_handoff(&f).await;
    let worker = worker(&f, UsefulnessJudge::new(0)).await;
    assert_eq!(worker.dispatch_learning().await.unwrap(), 1);
    assert!(worker.run_one().await.unwrap());
    // An ordinary registration changes no vote and leaves the ranking alone.
    lookup(&f, &g, Uuid::new_v4()).await;
    let before = ranking(&f, &g).await;
    assert!(before.1 > 0);
    register_again(&f, false, false).await;
    assert_eq!(eligible_grades(&f, &record.id).await, 1);
    assert_eq!(ranking(&f, &g).await, before);
    // Both directions of an exclusion change the votes.
    for (excluded, votes) in [(true, 0), (false, 1)] {
        lookup(&f, &g, Uuid::new_v4()).await;
        let (before, cached) = ranking(&f, &g).await;
        assert!(cached > 0);
        restrict(&f, excluded).await;
        assert_eq!(eligible_grades(&f, &record.id).await, votes);
        assert_eq!(ranking(&f, &g).await, (before + 1, 0), "{excluded}");
    }
    // The other incarnation never had a grade of its own.
    for (excluded, internal) in [(true, false), (false, true)] {
        lookup(&f, &g, Uuid::new_v4()).await;
        let (before, cached) = ranking(&f, &g).await;
        assert!(cached > 0);
        register_again(&f, excluded, internal).await;
        assert_eq!(eligible_grades(&f, &record.id).await, 0);
        assert_eq!(ranking(&f, &g).await, (before + 1, 0), "{excluded}");
        sqlx::query("UPDATE memory_capture_sources SET excluded=false,internal=false")
            .execute(&f.pool)
            .await
            .unwrap();
        assert_eq!(eligible_grades(&f, &record.id).await, 1);
    }
    // Another agent's restricted source counts in the same session only.
    for (same_session, votes) in [(false, 1), (true, 0)] {
        lookup(&f, &g, Uuid::new_v4()).await;
        let before = ranking(&f, &g).await;
        assert!(before.1 > 0);
        sqlx::query("INSERT INTO memory_capture_sources(id,binding_id,actor_id,session_id,host_id,workspace_id,repository_id,observation,agent,incarnation,lineage,excluded) SELECT gen_random_uuid(),binding_id,gen_random_uuid(),CASE WHEN $2 THEN session_id ELSE gen_random_uuid() END,host_id,workspace_id,repository_id,observation,agent,gen_random_uuid(),gen_random_uuid(),true FROM memory_capture_sources WHERE id=$1")
            .bind(f.source).bind(same_session).execute(&f.pool).await.unwrap();
        assert_eq!(eligible_grades(&f, &record.id).await, votes);
        let expected = if same_session {
            (before.0 + 1, 0)
        } else {
            before
        };
        assert_eq!(ranking(&f, &g).await, expected, "{same_session}");
    }
}

#[tokio::test]
async fn one_withdrawal_moves_the_global_snapshot_once_and_only_for_a_linked_grade() {
    for enabled in [true, false] {
        let f = fixture().await;
        sqlx::query("UPDATE memory_usefulness_grading SET enabled=$1,regrade_after='0'")
            .bind(enabled)
            .execute(&f.pool)
            .await
            .unwrap();
        let project = import_memory(&f).await;
        let (g, _) = global(&f).await;
        for _ in 0..3 {
            host_lookup(&f, &g, session(&f).await, Uuid::new_v4()).await;
        }
        final_handoff(&f).await;
        let linked: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM memory_feedback WHERE binding_id=$1 AND handoff_id IS NOT NULL",
        )
        .bind(g.binding_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        assert_eq!(linked > 0, enabled);
        if enabled {
            // Every linked delivery carries a grade of this handoff.
            sqlx::query("INSERT INTO memory_feedback(id,binding_id,tenant_id,receipt_id,item_id,item_revision,source,signal,score,actor_id,handoff_id) SELECT gen_random_uuid(),r.binding_id,f.tenant_id,r.id,f.item_id,f.item_revision,'judged.v1','positive',1,f.actor_id,f.handoff_id FROM memory_retrieval_receipts r CROSS JOIN (SELECT * FROM memory_feedback WHERE binding_id=$1 AND source='implicit.v2' LIMIT 1) f WHERE r.binding_id=$1")
                .bind(g.binding_id).execute(&f.pool).await.unwrap();
        }
        lookup(&f, &g, Uuid::new_v4()).await;
        let (before, cached) = ranking(&f, &g).await;
        assert!(cached > 0);
        // One statement invalidates the project half of all three lookups.
        erase(&f, project.lineage_id).await;
        let invalidated: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM memory_retrieval_receipts WHERE binding_id=$1 AND invalidated",
        )
        .bind(f.scope.binding_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        assert_eq!(invalidated, 3);
        let expected = if enabled {
            (before + 1, 0)
        } else {
            (before, cached)
        };
        assert_eq!(ranking(&f, &g).await, expected, "receipts, {enabled}");
        // One statement restricts every source of the session.
        register_again(&f, false, false).await;
        lookup(&f, &g, Uuid::new_v4()).await;
        let (before, cached) = ranking(&f, &g).await;
        assert!(cached > 0);
        let restricted = sqlx::query("UPDATE memory_capture_sources SET excluded=true")
            .execute(&f.pool)
            .await
            .unwrap();
        assert_eq!(restricted.rows_affected(), 2);
        let expected = if enabled {
            (before + 1, 0)
        } else {
            (before, cached)
        };
        assert_eq!(ranking(&f, &g).await, expected, "sources, {enabled}");
    }
}

#[tokio::test]
async fn the_alarm_sees_a_due_handoff_behind_an_older_queue_entry() {
    let mut f = fixture().await;
    let record = import_memory(&f).await;
    recall(&f).await;
    let earlier = final_handoff(&f).await.id;
    sqlx::query("UPDATE memory_feedback_judge_queue SET state='settled',settlement_reason='not_found',created_at=now()-interval '2 days'")
        .execute(&f.pool).await.unwrap();
    next_session(&mut f).await;
    recall(&f).await;
    let due = final_handoff(&f).await.id;
    let missing = || {
        sqlx::query_scalar::<_, bool>(include_str!("../../quality/missing_grades.sql"))
            .bind(f.scope.binding_id)
            .bind(time::OffsetDateTime::now_utc() + time::Duration::hours(3))
            .fetch_one(&f.pool)
    };
    // The earlier observation has its own queue entry; the due one has too.
    assert_eq!(queued(&f, &record.id).await, 2);
    assert!(!missing().await.unwrap());
    sqlx::query("DELETE FROM memory_feedback_judge_queue WHERE handoff_id=$1")
        .bind(due)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(missing().await.unwrap(), "an entry settled without verdict");
    // A miss covers one day; this one is two days older than the observation.
    sqlx::query("INSERT INTO memory_feedback(id,binding_id,tenant_id,receipt_id,item_id,item_revision,source,signal,score,actor_id,handoff_id,recorded_at) SELECT gen_random_uuid(),binding_id,tenant_id,receipt_id,item_id,item_revision,'judged.v1','negative',-1,actor_id,handoff_id,now()-interval '2 days' FROM memory_feedback WHERE handoff_id=$1 AND source='implicit.v2'")
        .bind(earlier).execute(&f.pool).await.unwrap();
    sqlx::query("UPDATE memory_feedback_judge_queue SET state='completed',settlement_reason=NULL")
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(missing().await.unwrap(), "a miss from two days before");
    // Item ids are unique within one account only.
    let (account, binding) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("WITH u AS (INSERT INTO users(display_name) VALUES('synthetic other owner') RETURNING id) INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) SELECT $1,id,$2,'other-owner' FROM u")
        .bind(account).bind(f.scope.authority_id).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,'project','other-project')")
        .bind(binding).bind(account).bind(Uuid::new_v4()).execute(&f.pool).await.unwrap();
    sqlx::query("UPDATE memory_feedback_judge_queue SET state='pending',binding_id=$1")
        .bind(binding)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(missing().await.unwrap(), "another account's entry");
}

/// EX-301: a confirmed automatic lookup of a project and its global memory,
/// with a session and a vote in each. Restricting either session moves both.
async fn voted_lookup(pool: &PgPool, actor: Uuid, [project, global]: [(Uuid, Uuid); 2]) {
    let event = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_recall_events(id,ticket_hash,account_id,binding_id,actor_id,client_event_id,automatic,expected_legs,acknowledged_at) SELECT $1,'fixture',account_id,id,$3,gen_random_uuid(),true,2,now() FROM memory_facade_bindings WHERE id=$2")
        .bind(event).bind(project.0).bind(actor).execute(pool).await.unwrap();
    for (binding, session) in [project, global] {
        let (receipt, item) = (Uuid::new_v4(), format!("item-{binding}"));
        sqlx::query("INSERT INTO memory_item_versions(tenant_id,binding_id,id,lineage_id,revision,recorded_from,created_at,is_latest,status,sensitivity,applicability_key,payload) SELECT account_id,id,$2,gen_random_uuid(),1,now(),now(),true,'active','normal',gen_random_uuid(),'{\"title\":\"synthetic\",\"valid_from\":\"2025-01-01\",\"trust_tier\":\"owner\",\"review_status\":\"approved\",\"instruction_risk\":\"low\",\"applicability\":{\"kind\":\"owner_preference\"}}' FROM memory_facade_bindings WHERE id=$1")
            .bind(binding).bind(&item).execute(pool).await.unwrap();
        sqlx::query("INSERT INTO memory_retrieval_receipts(id,binding_id,actor_id,purpose,source_revision,session_id,composition_id,learning_allowed,selection,hook,confirmed_at,emitted_positions) VALUES($1,$2,$3,'recall',1,$4,$5,true,jsonb_build_array(jsonb_build_object('id',$6::text,'revision',1)),true,now(),'{1}')")
            .bind(receipt).bind(binding).bind(actor).bind(session).bind(event).bind(&item).execute(pool).await.unwrap();
        sqlx::query("INSERT INTO memory_recall_event_legs(event_id,binding_id,actor_id,session_id,grant_revision,binding_revision,fence) VALUES($1,$2,$3,$4,1,1,'{}')")
            .bind(event).bind(binding).bind(actor).bind(session).execute(pool).await.unwrap();
        sqlx::query("INSERT INTO memory_feedback(id,binding_id,tenant_id,receipt_id,item_id,item_revision,source,signal,score,actor_id) SELECT gen_random_uuid(),id,account_id,$2,$4,1,'explicit.v1','positive',1,$3 FROM memory_facade_bindings WHERE id=$1")
            .bind(binding).bind(receipt).bind(actor).bind(&item).execute(pool).await.unwrap();
    }
}

/// EX-301: each exclusion holds the ranking snapshot of its own memory and then
/// needs the other's. PostgreSQL ends one of them, which must run once more.
#[tokio::test]
async fn a_project_and_a_global_session_are_excluded_at_the_same_moment() {
    let f = fixture().await;
    let (g, _) = global(&f).await;
    let sessions = [Uuid::new_v4(), Uuid::new_v4()];
    voted_lookup(
        &f.pool,
        f.scope.actor_id,
        [
            (f.scope.binding_id, sessions[0]),
            (g.binding_id, sessions[1]),
        ],
    )
    .await;
    let excluded = |scope: &Scope, session_id| {
        let mut observation = f.observation.clone();
        observation.repository_id = capture_repository(scope).unwrap();
        AttestedSource {
            session_id,
            observation,
            agent: "codex".into(),
            client_version: VERSION,
            run_id: None,
            incarnation: Uuid::new_v4(),
            lineage: Uuid::new_v4(),
            excluded: true,
            internal: false,
        }
    };
    let snapshots = async || -> Vec<i64> {
        sqlx::query_scalar("SELECT snapshot_revision FROM memory_item_store_state WHERE binding_id=ANY($1) ORDER BY binding_id=$2")
            .bind([f.scope.binding_id, g.binding_id]).bind(g.binding_id).fetch_all(&f.pool).await.unwrap()
    };
    let before = snapshots().await;
    // Both hold their own snapshot when they wait here to write their source.
    let mut hold = f.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE memory_capture_sources IN SHARE MODE")
        .execute(&mut *hold)
        .await
        .unwrap();
    let (project, owner, ()) = tokio::join!(
        f.capture
            .register_attested(&f.scope, &f.fence, excluded(&f.scope, sessions[0])),
        f.capture
            .register_attested(&g, &f.fence, excluded(&g, sessions[1])),
        async {
            both_waiting(&f.pool).await;
            hold.commit().await.unwrap();
        }
    );
    project.unwrap();
    owner.unwrap();
    let stored: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_capture_sources WHERE excluded AND session_id=ANY($1)",
    )
    .bind(sessions)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(stored, 2);
    // Each exclusion moved both snapshots once; the ended attempt left nothing.
    let after = snapshots().await;
    assert_eq!(after, [before[0] + 2, before[1] + 2]);
}

#[path = "vote_cases.rs"]
mod vote_cases;
