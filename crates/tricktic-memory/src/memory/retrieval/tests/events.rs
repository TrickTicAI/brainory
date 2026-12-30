use super::*;

mod holdout;
mod mem133;

pub(crate) async fn leg(f: &Fixture, global: bool, actor: Uuid) -> Scope {
    let mut s = f.scope.clone();
    s.binding_id = Uuid::new_v4();
    s.actor_id = actor;
    s.repository_id = if global { None } else { Some(Uuid::new_v4()) };
    s.scope_type = if global { "global_user" } else { "project" }.into();
    s.upstream_project_id = if global {
        s.upstream_owner_id.clone()
    } else {
        "other-project".into()
    };
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,$4,$5)")
        .bind(s.binding_id).bind(s.tenant_id).bind(s.repository_id).bind(&s.scope_type).bind(&s.upstream_project_id).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$4,$5,$6,false,now()+interval '1 hour')")
        .bind(Uuid::new_v4()).bind(s.binding_id).bind(actor).bind(Uuid::new_v4()).bind(&s.capabilities).bind(&s.sensitivities).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode) VALUES($1,true,ARRAY[1,1,1],1,true,'read_only')")
        .bind(s.binding_id).execute(&f.pool).await.unwrap();
    s
}
#[tokio::test]
async fn parallel_asked_admits_origin_before_global_and_rechecks_session() {
    let f = fixture().await;
    let global = leg(&f, true, Uuid::new_v4()).await;
    let session = Uuid::new_v4();
    let event = f
        .retrieval
        .event(
            &f.scope,
            &f.fence,
            json!({
                "action":"begin_parallel_asked","event_id":Uuid::new_v4(),"expected_legs":2,
                "automatic":false,"session_id":session
            }),
        )
        .await
        .unwrap();
    assert_eq!(event["parallel_asked"], true);
    let mut q = Recall {
        composition: Some(
            serde_json::from_value(json!({
                "event_id":event["event_id"],"ticket":event["ticket"]
            }))
            .unwrap(),
        ),
        ..Default::default()
    };
    let mut a = f.retrieval.gate(&global, &f.fence).await.unwrap();
    Retrieval::attach_event(&mut a, &q, false).await.unwrap();
    a.commit().await.unwrap();
    let mut a = f.retrieval.gate(&f.scope, &f.fence).await.unwrap();
    assert!(matches!(
        Retrieval::attach_event(&mut a, &q, false).await,
        Err(Error::Denied)
    ));
    q.session_id = Some(session);
    Retrieval::attach_event(&mut a, &q, false).await.unwrap();
}

#[tokio::test]
async fn parallel_automatic_admits_global_first_and_its_output_is_confirmed() {
    let f = empty_fixture().await;
    let g = leg(&f, true, Uuid::new_v4()).await;
    let session = Uuid::new_v4();
    let begin = |action: &str, automatic: bool, legs: i32, standing: bool| {
        let body = json!({"action":action,"event_id":Uuid::new_v4(),"expected_legs":legs,
            "automatic":automatic,"standing_only":standing,"session_id":session});
        f.retrieval.event(&f.scope, &f.fence, body)
    };
    for (action, automatic, legs, standing) in [
        ("begin_parallel_automatic", false, 2, false),
        ("begin_parallel_automatic", true, 1, false),
        ("begin_parallel_asked", true, 2, false),
        ("begin_parallel_asked", false, 2, true),
    ] {
        assert!(begin(action, automatic, legs, standing).await.is_err());
    }
    for standing in [false, true] {
        let v = begin("begin_parallel_automatic", true, 2, standing)
            .await
            .unwrap();
        assert_eq!(v["parallel_automatic"], true);
        assert!(v["parallel_asked"].is_null());
        let c: Composition =
            serde_json::from_value(json!({"event_id":v["event_id"],"ticket":v["ticket"]})).unwrap();
        let own = |s: Uuid| Recall {
            standing_only: standing,
            ..request(&c, s)
        };
        // Global memory arrives first; the project's own session still binds it.
        receipt(&f, &g, &own(Uuid::new_v4()), false).await;
        let mut a = f.retrieval.gate(&f.scope, &f.fence).await.unwrap();
        assert!(Retrieval::attach_event(&mut a, &own(Uuid::new_v4()), true)
            .await
            .is_err());
        drop(a);
        assert!(acknowledge(&f, &c).await.is_err(), "one lookup is missing");
        receipt(&f, &f.scope, &own(session), false).await;
        acknowledge(&f, &c).await.unwrap();
    }
    assert_eq!(health(&f).await["output_acknowledged"], 2);
}

async fn begin(f: &Fixture, client: Uuid) -> Composition {
    let v = f
        .retrieval
        .event(
            &f.scope,
            &f.fence,
            json!({"action":"begin","event_id":client,"automatic":true,"expected_legs":2}),
        )
        .await
        .unwrap();
    serde_json::from_value(json!({"event_id":v["event_id"],"ticket":v["ticket"]})).unwrap()
}
fn request(c: &Composition, session: Uuid) -> Recall {
    Recall {
        query: "synthetic".into(),
        automatic: true,
        query_source: Some("task_start".into()),
        session_id: Some(session),
        composition: Some(c.clone()),
        automatic_event_id: Some(Uuid::new_v4()),
        ..Default::default()
    }
}
async fn receipt(f: &Fixture, s: &Scope, q: &Recall, skipped: bool) {
    let mut a = f.retrieval.gate(s, &f.fence).await.unwrap();
    let event = Retrieval::attach_event(&mut a, q, true).await.unwrap();
    sqlx::query("INSERT INTO memory_retrieval_receipts(id,binding_id,actor_id,session_id,purpose,source_revision,selection,hook,composition_id,automatic_event_id,automatic_trigger,automatic_skip_reason) VALUES($1,$2,$3,$4,'recall',1,'[]',true,$5,$6,'task_boundary',$7)")
        .bind(Uuid::new_v4()).bind(s.binding_id).bind(s.actor_id).bind(q.session_id).bind(event).bind(q.automatic_event_id)
        .bind(skipped.then_some("task_unchanged")).execute(&mut *a.tx).await.unwrap();
    a.commit().await.unwrap();
}
async fn health(f: &Fixture) -> Value {
    sqlx::query_scalar("SELECT memory_recall_event_health($1,clock_timestamp())")
        .bind(f.scope.binding_id)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}
async fn counts(f: &Fixture, legacy: bool) -> (i64, i64, i64) {
    let sql = if legacy {
        include_str!("../../quality/automatic_legacy.sql")
    } else {
        include_str!("../../quality/automatic.sql")
    };
    sqlx::query_as(sql)
        .bind(f.scope.binding_id)
        .bind(OffsetDateTime::now_utc())
        .fetch_one(&f.pool)
        .await
        .unwrap()
}
async fn acknowledge(f: &Fixture, c: &Composition) -> Result<Value> {
    f.retrieval
        .event(
            &f.scope,
            &f.fence,
            json!({"action":"acknowledge_output","event_id":c.event_id,"ticket":c.ticket}),
        )
        .await
}

#[tokio::test]
async fn native_sessions_managed_actors_threshold_and_duplicates() {
    for different_actor in [false, true] {
        let f = empty_fixture().await;
        let g = leg(
            &f,
            true,
            if different_actor {
                Uuid::new_v4()
            } else {
                f.scope.actor_id
            },
        )
        .await;
        for index in 0..20 {
            let client_id = Uuid::new_v4();
            let c = begin(&f, client_id).await;
            assert!(f.retrieval.event(&f.scope,&f.fence,json!({"action":"begin","event_id":client_id,"automatic":true,"expected_legs":2})).await.is_err());
            let p = request(&c, Uuid::new_v4());
            let q = request(
                &c,
                if different_actor {
                    p.session_id.unwrap()
                } else {
                    Uuid::new_v4()
                },
            );
            receipt(&f, &f.scope, &p, false).await;
            receipt(&f, &g, &q, false).await;
            receipt(&f, &g, &q, false).await; // callback duplicates do not inflate.
            assert_eq!(counts(&f, false).await.0, 2 * (index + 1));
            assert_eq!(counts(&f, true).await.0, index + 1);
            if index == 18 {
                assert_eq!(health(&f).await["eligible_boundaries"], 19);
            }
        }
        let h = health(&f).await;
        assert_eq!(h["eligible_boundaries"], 20);
        assert_eq!(h["composed_successful"], 20);
        assert_eq!(h["output_acknowledged"], 0);
    }
}

#[tokio::test]
async fn global_failure_skip_unfinished_and_output_ack_are_separate() {
    let f = empty_fixture().await;
    let g = leg(&f, true, Uuid::new_v4()).await;
    let c = begin(&f, Uuid::new_v4()).await;
    let p = request(&c, Uuid::new_v4());
    let q = request(&c, Uuid::new_v4());
    receipt(&f, &f.scope, &p, false).await;
    let observation = f
        .retrieval
        .observe_start(&g, &f.fence, &q, true, TASK_START_MS)
        .await
        .unwrap();
    assert_eq!(health(&f).await["composed_unfinished"], 1);
    f.retrieval
        .observe_end(observation, &Err(Error::Timeout), &json!({}))
        .await;
    assert_eq!(health(&f).await["composed_failed"], 1);
    assert!(acknowledge(&f, &c).await.is_err());
    let c = begin(&f, Uuid::new_v4()).await;
    receipt(&f, &f.scope, &request(&c, Uuid::new_v4()), true).await;
    receipt(&f, &g, &request(&c, Uuid::new_v4()), true).await;
    assert_eq!(health(&f).await["composed_skipped"], 1);
    assert_eq!(counts(&f, false).await, (1, 0, 2));
    let c = begin(&f, Uuid::new_v4()).await;
    receipt(&f, &f.scope, &request(&c, Uuid::new_v4()), false).await;
    receipt(&f, &g, &request(&c, Uuid::new_v4()), false).await;
    sqlx::query("UPDATE memory_retrieval_receipts SET selection='[{\"id\":\"synthetic\"}]' WHERE composition_id=$1").bind(c.event_id).execute(&f.pool).await.unwrap();
    assert_eq!(health(&f).await["selected_without_ack"], 1);
    acknowledge(&f, &c).await.unwrap();
    acknowledge(&f, &c).await.unwrap();
    assert_eq!(health(&f).await["output_acknowledged"], 1);
    sqlx::query("UPDATE memory_retrieval_receipts SET withheld=true WHERE composition_id=$1")
        .bind(c.event_id)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(health(&f).await["output_acknowledged"], 0);
    assert_eq!(health(&f).await["composed_unknown"], 1);
}

#[tokio::test]
async fn guessed_ticket_cross_tenant_conflicting_mapping_and_revocation_deny() {
    let f = empty_fixture().await;
    let other = empty_fixture_with_pool(f.pool.clone()).await;
    let c = begin(&f, Uuid::new_v4()).await;
    let p = request(&c, Uuid::new_v4());
    receipt(&f, &f.scope, &p, false).await;
    for (scope, ticket) in [
        (
            &f.scope,
            Composition {
                ticket: Uuid::new_v4(),
                ..c.clone()
            },
        ),
        (&other.scope, c.clone()),
    ] {
        let mut a = f.retrieval.gate(scope, &f.fence).await.unwrap();
        assert!(
            Retrieval::attach_event(&mut a, &request(&ticket, Uuid::new_v4()), true)
                .await
                .is_err()
        );
    }
    let g = leg(&f, true, Uuid::new_v4()).await;
    let q = request(&c, Uuid::new_v4());
    receipt(&f, &g, &q, false).await;
    let conflict = leg(&f, false, g.actor_id).await;
    sqlx::query("INSERT INTO memory_retrieval_receipts(id,binding_id,actor_id,session_id,purpose,source_revision,selection) VALUES($1,$2,$3,$4,'recall',1,'[]')")
        .bind(Uuid::new_v4()).bind(conflict.binding_id).bind(g.actor_id).bind(q.session_id).execute(&f.pool).await.unwrap();
    assert_eq!(health(&f).await["composed_unknown"], 1);
    assert_eq!(counts(&f, false).await.0, 0);
    let c = begin(&f, Uuid::new_v4()).await;
    receipt(&f, &f.scope, &request(&c, Uuid::new_v4()), false).await;
    receipt(&f, &g, &request(&c, Uuid::new_v4()), false).await;
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=now() WHERE binding_id=$1")
        .bind(g.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(health(&f).await["composed_unknown"], 2);
    assert!(acknowledge(&f, &c).await.is_err());
}

#[tokio::test]
async fn erased_excluded_internal_sources_and_invalidated_receipts_remove_attribution() {
    for field in ["erased", "excluded", "internal", "invalidated"] {
        let f = empty_fixture().await;
        let g = leg(&f, true, Uuid::new_v4()).await;
        let c = begin(&f, Uuid::new_v4()).await;
        let p = request(&c, Uuid::new_v4());
        receipt(&f, &f.scope, &p, false).await;
        receipt(&f, &g, &request(&c, Uuid::new_v4()), false).await;
        if field == "invalidated" {
            sqlx::query(
                "UPDATE memory_retrieval_receipts SET invalidated=true WHERE composition_id=$1",
            )
            .bind(c.event_id)
            .execute(&f.pool)
            .await
            .unwrap();
        } else {
            let sql=format!("INSERT INTO memory_capture_sources(id,binding_id,actor_id,session_id,host_id,workspace_id,repository_id,observation,agent,incarnation,lineage,{field}) VALUES($1,$2,$3,$4,$1,$1,$5,'{{}}','codex',$1,$1,true)");
            sqlx::query(&sql)
                .bind(Uuid::new_v4())
                .bind(f.scope.binding_id)
                .bind(f.scope.actor_id)
                .bind(p.session_id)
                .bind(f.scope.repository_id)
                .execute(&f.pool)
                .await
                .unwrap();
        }
        assert_eq!(health(&f).await["composed_unknown"], 1, "{field}");
        assert_eq!(counts(&f, false).await.0, 0, "{field}");
        assert!(acknowledge(&f, &c).await.is_err(), "{field}");
    }
}

#[tokio::test]
async fn actual_recall_links_receipt_and_observation_without_changing_selection() {
    let f = fixture().await;
    let mut q = query();
    let v = f
        .retrieval
        .event(
            &f.scope,
            &f.fence,
            json!({"action":"begin","event_id":Uuid::new_v4(),"automatic":false,"expected_legs":1}),
        )
        .await
        .unwrap();
    q.composition = Some(
        serde_json::from_value(json!({"event_id":v["event_id"],"ticket":v["ticket"]})).unwrap(),
    );
    let reply = f
        .retrieval
        .recall(&f.scope, &f.fence, q, false)
        .await
        .unwrap();
    let counts:(i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM memory_retrieval_receipts WHERE composition_id=$1),(SELECT count(*) FROM memory_recall_observations WHERE composition_id=$1 AND outcome IS NOT NULL)")
        .bind(v["event_id"].as_str().unwrap().parse::<Uuid>().unwrap()).fetch_one(&f.pool).await.unwrap();
    assert_eq!(counts, (1, 1));
    assert!(!reply["items"].as_array().unwrap().is_empty());
    assert!(!reply.to_string().contains(v["ticket"].as_str().unwrap()));
}

mod windows;

#[tokio::test]
async fn exact_scoped_item_confirmation_is_atomic_and_fenced() {
    let f = empty_fixture().await;
    let g = leg(&f, true, Uuid::new_v4()).await;
    let insight = crate::memory::insight::Insight::new(f.store.clone());
    let c = begin(&f, Uuid::new_v4()).await;
    receipt(&f, &f.scope, &request(&c, Uuid::new_v4()), false).await;
    receipt(&f, &g, &request(&c, Uuid::new_v4()), false).await;
    let selected = json!([{"id":"mem_example","revision":2,"section":"theme"}]);
    let global: Uuid = sqlx::query_scalar(
        "UPDATE memory_retrieval_receipts SET selection=$1 WHERE binding_id=$2 RETURNING id",
    )
    .bind(&selected)
    .bind(g.binding_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    let project: Uuid =
        sqlx::query_scalar("SELECT id FROM memory_retrieval_receipts WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let claim = json!({"action":"acknowledge_output","event_id":c.event_id,"ticket":c.ticket,
        "outputs":[{"leg":"project","receipt_id":project,"emitted":[]},
            {"leg":"global_user","receipt_id":global,"emitted":selected}]});
    for (pointer, value) in [
        ("/outputs/1/receipt_id", json!(project)),
        ("/outputs/1/leg", json!("project")),
        ("/outputs/1/emitted/0/revision", json!(3)),
        ("/outputs/1/emitted/0/id", json!("mem_other")),
        ("/outputs/1/emitted/0/section", json!("task")),
        ("/outputs/1/emitted", json!([selected[0], selected[0]])),
        ("/outputs", json!([claim["outputs"][0]])),
    ] {
        let mut invalid = claim.clone();
        *invalid.pointer_mut(pointer).unwrap() = value;
        assert!(f
            .retrieval
            .event(&f.scope, &f.fence, invalid)
            .await
            .is_err());
    }
    let before = insight.scoreboard(&f.scope, &f.fence, None).await.unwrap();
    assert_eq!(before["automatic_briefing"]["unknown_receipts"], 2);
    assert_eq!(before["automatic_briefing"]["unknown_items"], 1);
    assert_eq!(before["automatic_briefing"]["omitted"], 0);
    assert!(before["automatic_briefing"]["rating_coverage"].is_null());
    f.retrieval
        .event(&f.scope, &f.fence, claim.clone())
        .await
        .unwrap();
    let mut changed = claim.clone();
    changed["outputs"][1]["emitted"] = json!([]);
    assert!(matches!(
        f.retrieval.event(&f.scope, &f.fence, changed).await,
        Err(Error::Conflict)
    ));
    let after = insight.scoreboard(&f.scope, &f.fence, None).await.unwrap();
    assert_eq!(after["automatic_briefing"]["shown"], 1);
    assert_eq!(after["automatic_briefing"]["confirmed_empty"], 1);
    assert_eq!(after["automatic_briefing"]["unknown_outcomes"], 1);
    assert_eq!(health(&f).await["acknowledged_nonempty_boundaries"], 1);
    sqlx::query("UPDATE memory_retrieval_receipts SET invalidated=true,selection=NULL WHERE id=$1")
        .bind(global)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(f.retrieval.event(&f.scope, &f.fence, claim).await.is_err());
    let erased = insight.scoreboard(&f.scope, &f.fence, None).await.unwrap();
    assert_eq!(erased["automatic_briefing"]["shown"], 0);
    assert_eq!(health(&f).await["acknowledged_nonempty_boundaries"], 0);
}

#[tokio::test]
async fn acknowledged_rule_cuts_record_positions_and_reasons_not_credit() {
    let f = empty_fixture().await;
    let g = leg(&f, true, Uuid::new_v4()).await;
    let c = begin(&f, Uuid::new_v4()).await;
    receipt(&f, &f.scope, &request(&c, Uuid::new_v4()), false).await;
    receipt(&f, &g, &request(&c, Uuid::new_v4()), false).await;
    let selected = json!([{"id":"mem_first","revision":1,"section":"theme"},
                        {"id":"mem_second","revision":1,"section":"theme"}]);
    let global: Uuid = sqlx::query_scalar(
        "UPDATE memory_retrieval_receipts SET selection=$1 WHERE binding_id=$2 RETURNING id",
    )
    .bind(&selected)
    .bind(g.binding_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    let project: Uuid =
        sqlx::query_scalar("SELECT id FROM memory_retrieval_receipts WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let claim = json!({"action":"acknowledge_output","event_id":c.event_id,"ticket":c.ticket,
        "outputs":[{"leg":"project","receipt_id":project,"emitted":[]},
        {"leg":"global_user","receipt_id":global,"emitted":[],"before_presentation":[selected[0]]}]});
    let mut invalid = claim.clone();
    invalid["outputs"][1]["before_presentation"][0]["revision"] = json!(2);
    assert!(f
        .retrieval
        .event(&f.scope, &f.fence, invalid)
        .await
        .is_err());
    f.retrieval.event(&f.scope, &f.fence, claim).await.unwrap();
    let (positions,reasons):(Vec<i32>,Value)=sqlx::query_as("SELECT emitted_positions,delivery_accounting->'rule_drops' FROM memory_retrieval_receipts WHERE id=$1").bind(global).fetch_one(&f.pool).await.unwrap();
    assert!(positions.is_empty());
    assert_eq!(
        reasons,
        json!([{"position":1,"reason":"presentation"},{"position":2,"reason":"briefing_budget"}])
    );
}

/// One task start whose project lookup selected the fixture's memory, ready to
/// acknowledge: its receipt and the claim.
async fn shown(f: &Fixture, session: Uuid) -> (Uuid, Value) {
    let v = f
        .retrieval
        .event(
            &f.scope,
            &f.fence,
            json!({"action":"begin","event_id":Uuid::new_v4(),"automatic":true,"expected_legs":1}),
        )
        .await
        .unwrap();
    let c: Composition =
        serde_json::from_value(json!({"event_id":v["event_id"],"ticket":v["ticket"]})).unwrap();
    receipt(f, &f.scope, &request(&c, session), false).await;
    let items = json!([{"id":f.record.id,"revision":f.record.revision,"section":"task"}]);
    let found: Uuid = sqlx::query_scalar("UPDATE memory_retrieval_receipts SET selection=$1,learning_allowed=true WHERE composition_id=$2 RETURNING id")
        .bind(&items).bind(c.event_id).fetch_one(&f.pool).await.unwrap();
    let claim = json!({"action":"acknowledge_output","event_id":c.event_id,"ticket":c.ticket,
        "outputs":[{"leg":"project","receipt_id":found,"emitted":items}]});
    (found, claim)
}

#[tokio::test]
async fn a_confirmation_commits_without_any_repeat_record() {
    // EX-293: storing a repeat read 30 days of receipts inside this
    // transaction, outlasted the client's four seconds and rolled one in five
    // confirmations back. Its own database, because this test moves a table.
    let (pool, _scratch) = crate::db::scratch::ScratchDatabase::migrated("confirmation").await;
    let mut f = empty_fixture_with_pool(pool).await;
    import(&f, vec![version(f.record.clone())]).await.unwrap();
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs = vec![2, 1, 1];
    // Two sessions are shown the same memory. Without its table, a confirmation
    // that reads or writes feedback fails at once instead of only being slow.
    sqlx::query("ALTER TABLE memory_feedback RENAME TO memory_feedback_moved")
        .execute(&f.pool)
        .await
        .unwrap();
    for _ in 0..2 {
        let (receipt, claim) = shown(&f, Uuid::new_v4()).await;
        // The second acknowledgement of each pair is the client's retry.
        for _ in 0..2 {
            let reply = f
                .retrieval
                .event(&f.scope, &f.fence, claim.clone())
                .await
                .unwrap();
            assert_eq!(reply["acknowledged"], true);
        }
        let positions: Option<Vec<i32>> = sqlx::query_scalar(
            "SELECT emitted_positions FROM memory_retrieval_receipts WHERE id=$1",
        )
        .bind(receipt)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        assert_eq!(positions, Some(vec![1]));
    }
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_feedback_moved")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(stored, 0);
}
