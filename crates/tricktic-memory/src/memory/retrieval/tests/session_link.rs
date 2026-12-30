use super::*;

#[tokio::test]
async fn marks_after_startup_hook_and_mcp_recall_reach_deliberate_use() {
    let mut f = fixture().await;
    f.scope.actor_kind = ActorKind::Agent;
    f.scope.capabilities.push("memory.mark_useful".into());
    sqlx::query("UPDATE memory_facade_grants SET actor_kind='agent',capabilities=$2,token_hash=$3 WHERE id=$1")
        .bind(f.grant)
        .bind(&f.scope.capabilities)
        .bind(crate::auth::hash_secret("memagent_synthetic_mark_fixture"))
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs = vec![2, 1, 1];
    let now = OffsetDateTime::now_utc();
    let inputs = || async {
        sqlx::query_scalar::<_, Value>(include_str!("../../quality/inputs.sql"))
            .bind(f.scope.binding_id)
            .bind(now - time::Duration::days(1))
            .bind(OffsetDateTime::now_utc() + time::Duration::seconds(1))
            .fetch_one(&f.pool)
            .await
            .unwrap()
    };
    for (index, hook) in [true, false].into_iter().enumerate() {
        // No capture source exists yet: startup and deliberate recall can both
        // precede the first handoff. The authenticated receipt owns the mark.
        let mut q = query();
        q.session_id = Some(Uuid::new_v4());
        q.automatic = hook;
        let reply = f.retrieval.dispatch_retrieval(request(&f, "/api/v1/memory/mcp",
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"recall","arguments":q}})))
            .await.unwrap();
        let recalled = &reply.body["result"]["structuredContent"]["recall"];
        assert_eq!(recalled["items"][0]["recall_id"], recalled["recall_id"]);
        if hook {
            sqlx::query("UPDATE memory_retrieval_receipts SET confirmed_at=now(),emitted_positions=ARRAY[1] WHERE id=$1::uuid")
        .bind(recalled["recall_id"].as_str().unwrap()).execute(&f.pool).await.unwrap();
        }
        assert_eq!(
            inputs().await["live_quality"]["daily"]["deliberate_use"]
                ["sessions_with_deliberate_use"],
            if hook { 0 } else { 2 }
        );
        let args = json!({"memory_item_id":f.record.id,"recall_id":recalled["recall_id"],
            "verdict":if hook {"useful"} else {"not_useful"}});
        let mut mark = request(
            &f,
            "/api/v1/memory/mcp",
            json!({"jsonrpc":"2.0","id":2,
            "method":"tools/call","params":{"name":"memory.mark_useful","arguments":args}}),
        );
        mark.idempotency_key = Some(format!("mark-session-{index}"));
        let saved = f.retrieval.dispatch_retrieval(mark.clone()).await.unwrap();
        assert!(saved.body["error"].is_null(), "{}", saved.body);
        let result = &saved.body["result"]["structuredContent"]["mark_useful"];
        assert_eq!(result["source"], "explicit.v1");
        assert_eq!(result["recall_id"], recalled["recall_id"]);
        assert!(result["receipt_id"].is_string());
        assert_eq!(
            f.retrieval
                .dispatch_retrieval(mark.clone())
                .await
                .unwrap()
                .body,
            saved.body
        );
        assert_eq!(
            inputs().await["live_quality"]["daily"]["deliberate_use"]
                ["sessions_with_deliberate_use"],
            index + 1
        );
        // A wrong receipt and another actor's receipt do not prove delivery.
        mark.idempotency_key = Some(format!("wrong-receipt-{index}"));
        mark.body["params"]["arguments"]["recall_id"] = json!(Uuid::new_v4());
        assert_eq!(
            f.retrieval
                .dispatch_retrieval(mark.clone())
                .await
                .unwrap()
                .body["error"]["data"]["code"],
            "memory_not_shown"
        );
        mark.body["params"]["arguments"]["recall_id"] = recalled["recall_id"].clone();
        sqlx::query("UPDATE memory_retrieval_receipts SET actor_id=$2 WHERE id=$1")
            .bind(
                recalled["recall_id"]
                    .as_str()
                    .unwrap()
                    .parse::<Uuid>()
                    .unwrap(),
            )
            .bind(Uuid::new_v4())
            .execute(&f.pool)
            .await
            .unwrap();
        assert_eq!(
            f.retrieval.dispatch_retrieval(mark).await.unwrap().body["error"]["data"]["code"],
            "memory_not_shown"
        );
    }
    let rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_feedback WHERE binding_id=$1 AND source='explicit.v1'",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(rows, 2);
}

#[tokio::test]
async fn recall_sessions_survive_hook_mcp_and_feed_scorecard() {
    let f = fixture().await;
    let sessions = [Uuid::new_v4(), Uuid::new_v4()];
    for (index, session) in sessions.into_iter().enumerate() {
        sqlx::query("INSERT INTO memory_capture_sources(id,binding_id,actor_id,session_id,host_id,workspace_id,repository_id,observation,agent,incarnation,lineage) VALUES($1,$2,$3,$4,$1,$1,$5,'{}','codex',$1,$1)")
            .bind(Uuid::new_v4()).bind(f.scope.binding_id).bind(f.scope.actor_id).bind(session).bind(f.scope.repository_id)
            .execute(&f.pool).await.unwrap();
        let mut q = query();
        q.session_id = Some(session);
        q.automatic = index == 0;
        let reply = f.retrieval.dispatch_retrieval(request(
            &f, "/api/v1/memory/mcp",
            json!({"jsonrpc":"2.0","id":index,"method":"tools/call","params":{"name":"recall","arguments":q}}),
        )).await.unwrap();
        let id: Uuid = serde_json::from_value(
            reply.body["result"]["structuredContent"]["recall"]["recall_id"].clone(),
        )
        .unwrap();
        let row: (Option<Uuid>, bool, i32) = sqlx::query_as("SELECT session_id,hook,jsonb_array_length(selection) FROM memory_retrieval_receipts WHERE id=$1")
            .bind(id).fetch_one(&f.pool).await.unwrap();
        assert_eq!(row, (Some(session), index == 0, 1));
        if row.1 {
            sqlx::query("UPDATE memory_retrieval_receipts SET confirmed_at=now(),emitted_positions=ARRAY[1] WHERE id=$1")
                .bind(id).execute(&f.pool).await.unwrap();
        }
    }
    let unlinked = f
        .retrieval
        .recall(&f.scope, &f.fence, query(), false)
        .await
        .unwrap();
    let id: Uuid = serde_json::from_value(unlinked["recall_id"].clone()).unwrap();
    let session: Option<Uuid> =
        sqlx::query_scalar("SELECT session_id FROM memory_retrieval_receipts WHERE id=$1")
            .bind(id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(session, None);
    let now = time::OffsetDateTime::now_utc();
    let inputs: Value = sqlx::query_scalar(include_str!("../../quality/inputs.sql"))
        .bind(f.scope.binding_id)
        .bind(now - time::Duration::days(1))
        .bind(now + time::Duration::seconds(1))
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        inputs["live_quality"]["daily"]["sessions_with_nonempty_recall"],
        2
    );
}

#[tokio::test]
async fn receipt_backfill_requires_exact_request_binding_actor_and_session() {
    let f = fixture().await;
    let session = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_capture_sources(id,binding_id,actor_id,session_id,host_id,workspace_id,repository_id,observation,agent,incarnation,lineage) VALUES($1,$2,$3,$4,$1,$1,$5,'{}','codex',$1,$1)")
        .bind(Uuid::new_v4()).bind(f.scope.binding_id).bind(f.scope.actor_id).bind(session).bind(f.scope.repository_id)
        .execute(&f.pool).await.unwrap();
    let other = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) SELECT $1,account_id,$1,'project','other-fixture' FROM memory_facade_bindings WHERE id=$2")
        .bind(other).bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    let mut ids = Vec::new();
    // Exact evidence, missing, malformed, wrong session, wrong actor, wrong
    // binding, withheld, invalidated, excluded source, and already linked.
    let excluded = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_capture_sources(id,binding_id,actor_id,session_id,host_id,workspace_id,repository_id,observation,agent,incarnation,lineage,excluded) VALUES($1,$2,$3,$4,$1,$1,$5,'{}','codex',$1,$1,true)")
        .bind(Uuid::new_v4()).bind(f.scope.binding_id).bind(f.scope.actor_id).bind(excluded).bind(f.scope.repository_id).execute(&f.pool).await.unwrap();
    for n in 0..10 {
        let id = Uuid::new_v4();
        let evidence = match n {
            1 => Value::Null,
            2 => json!("not-a-uuid"),
            3 => json!(Uuid::new_v4()),
            8 => json!(excluded),
            _ => json!(session),
        };
        // Another binding in the same disposable database, not another pool.
        let binding = if n == 5 { other } else { f.scope.binding_id };

        sqlx::query("INSERT INTO memory_retrieval_receipts(id,binding_id,actor_id,purpose,source_revision,selection,recall_request,withheld,invalidated,session_id) VALUES($1,$2,$3,'recall',1,'[]',$4,$5,$6,$7)")
            .bind(id).bind(binding).bind(if n==4 {Uuid::new_v4()} else {f.scope.actor_id})
            .bind(json!({"session_id":evidence})).bind(n==6).bind(n==7).bind((n==9).then_some(excluded))
            .execute(&f.pool).await.unwrap();
        ids.push((id, n));
    }
    for _ in 0..2 {
        sqlx::raw_sql(include_str!(
            "../../../../../../migrations/20261013002100_memory_recall_session_link.sql"
        ))
        .execute(&f.pool)
        .await
        .unwrap();
    }
    for (id, n) in ids {
        let stored: Option<Uuid> =
            sqlx::query_scalar("SELECT session_id FROM memory_retrieval_receipts WHERE id=$1")
                .bind(id)
                .fetch_one(&f.pool)
                .await
                .unwrap();
        assert_eq!(
            stored,
            if n == 0 {
                Some(session)
            } else if n == 9 {
                Some(excluded)
            } else {
                None
            },
            "case {n}"
        );
    }
}
