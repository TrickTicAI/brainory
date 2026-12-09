use super::*;

mod holdout;
mod mem133;

async fn leg(f: &Fixture, global: bool, actor: Uuid) -> Scope {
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
