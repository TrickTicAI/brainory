//! EX-298: the project and the global lookup of one prompt share one vector.
use super::query::serving;
use super::*;
use crate::memory::providers::registry::Error as ProviderError;
use memory_protocol::memory::retrieval::ModelSpace;
use std::time::Duration;

/// Another scope with the same model choice: the global scope of the fixture's
/// account, or a project of a different account.
async fn neighbour(f: &Fixture, r: &Reference, same_account: bool) -> (Reference, ModelSpace) {
    let mut scope = r.scope.clone();
    scope.binding_id = Uuid::new_v4();
    let space_id = Uuid::new_v4();
    let mut rows = vec![];
    if same_account {
        scope.scope_type = "global_user".into();
        scope.upstream_project_id = "global".into();
        scope.repository_id = None;
    } else {
        scope.tenant_id = Uuid::new_v4();
        scope.actor_id = Uuid::new_v4();
        scope.upstream_owner_id = "another-owner".into();
        let user: Uuid = sqlx::query_scalar(
            "INSERT INTO users(display_name) VALUES('synthetic neighbour') RETURNING id",
        )
        .fetch_one(&f.pool)
        .await
        .unwrap();
        rows.push((
            "memory_facade_accounts",
            "id=$1",
            f.scope.tenant_id,
            json!({"id":scope.tenant_id,"user_id":user,"upstream_owner_id":scope.upstream_owner_id}),
        ));
    }
    let own = json!({"binding_id":scope.binding_id});
    let by_binding = "binding_id=$1";
    let source = f.scope.binding_id;
    rows.extend([
        (
            "memory_facade_bindings",
            "id=$1",
            source,
            json!({"id":scope.binding_id,"account_id":scope.tenant_id,
                "repository_id":scope.repository_id,"scope_type":scope.scope_type,
                "upstream_project_id":scope.upstream_project_id}),
        ),
        (
            "memory_facade_grants",
            by_binding,
            source,
            json!({"id":Uuid::new_v4(),"credential_id":Uuid::new_v4(),
                "binding_id":scope.binding_id,"actor_id":scope.actor_id}),
        ),
        (
            "memory_item_store_state",
            by_binding,
            source,
            json!({"binding_id":scope.binding_id,"idempotency_secret":Uuid::new_v4()}),
        ),
        (
            "memory_provider_policies",
            "scope_id=$1",
            source,
            json!({"tenant_id":scope.tenant_id,"scope_id":scope.binding_id}),
        ),
        (
            "memory_provider_assignments",
            by_binding,
            source,
            own.clone(),
        ),
        (
            "memory_embedding_spaces",
            by_binding,
            source,
            json!({"binding_id":scope.binding_id,"id":space_id}),
        ),
        (
            "memory_embedding_reads",
            by_binding,
            source,
            json!({"binding_id":scope.binding_id,"space_id":space_id,"previous_space_id":null}),
        ),
        ("memory_retrieval_config", by_binding, source, own),
    ]);
    if !same_account {
        rows.push((
            "memory_provider_policies",
            "scope_id=$1",
            f.scope.tenant_id,
            json!({"tenant_id":scope.tenant_id,"scope_id":scope.tenant_id}),
        ));
    }
    for (table, filter, id, changes) in rows {
        // Table names and filters are the constants above.
        sqlx::query(&format!(
            "INSERT INTO {table} SELECT (jsonb_populate_record(t,$2)).* FROM {table} t WHERE {filter} ON CONFLICT DO NOTHING"
        ))
        .bind(id)
        .bind(changes)
        .execute(&f.pool)
        .await
        .unwrap_or_else(|e| panic!("{table}: {e}"));
    }
    let (space, revision): (Value, i64) = sqlx::query_as(
        "SELECT model_space,revision FROM memory_retrieval_config WHERE binding_id=$1",
    )
    .bind(scope.binding_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    (
        Reference {
            scope,
            egress_revision: revision,
            ..r.clone()
        },
        serde_json::from_value(space).unwrap(),
    )
}
async fn receipts(f: &Fixture) -> Vec<(Uuid, String)> {
    sqlx::query_as("SELECT binding_id,state FROM memory_provider_usage WHERE purpose='recall' ORDER BY created_at")
        .fetch_all(&f.pool)
        .await
        .unwrap()
}
/// Time for a lookup to send a request it should not send. On a slow host the
/// check sees less; it cannot fail for that reason.
const SETTLED: Duration = Duration::from_millis(300);
const LIMIT: Duration = Duration::from_secs(20);

#[tokio::test]
async fn project_and_global_lookups_in_flight_together_send_one_request() {
    let f = Fixture::new(1).await;
    let (r, space) = serving(&f).await;
    let (global, global_space) = neighbour(&f, &r, true).await;
    let before = f.fake.calls.load(Ordering::SeqCst);
    f.fake.behavior.store(3, Ordering::SeqCst);
    let query = "synthetic shared prompt";
    let both = async {
        tokio::join!(
            f.providers.query_embedding(&r, &space, query),
            f.providers.query_embedding(&global, &global_space, query)
        )
    };
    let reply = async {
        f.fake.started.notified().await;
        tokio::time::sleep(SETTLED).await;
        assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 1);
        f.fake.release.notify_one();
    };
    let ((project, everywhere), ()) =
        tokio::time::timeout(LIMIT, async { tokio::join!(both, reply) })
            .await
            .unwrap();
    let (project, everywhere) = (project.unwrap(), everywhere.unwrap());
    // Ranking gets the same numbers under each lookup's own model space.
    assert_eq!(project.vector, everywhere.vector);
    assert_eq!((&project.space, &everywhere.space), (&space, &global_space));
    let used = receipts(&f).await;
    assert_eq!(used.len(), 1, "one paid call has one usage row");
    assert_eq!(used[0].1, "succeeded");
    // Later lookups of the same prompt use it too; other text does not.
    f.fake.behavior.store(0, Ordering::SeqCst);
    f.providers
        .query_embedding(&global, &global_space, query)
        .await
        .unwrap();
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 1);
    f.providers
        .query_embedding(&global, &global_space, "synthetic other prompt")
        .await
        .unwrap();
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 2);
}

/// EX-310: a task start embeds its text for the project lookup, the global
/// lookup and the owner rules. All three are one paid call and one usage row.
#[tokio::test]
async fn the_three_parts_of_one_task_start_send_one_request() {
    let f = Fixture::new(1).await;
    let (r, _) = serving(&f).await;
    let (global, space) = neighbour(&f, &r, true).await;
    sqlx::query(
        "INSERT INTO memory_rule_settings(binding_id,enabled,max_bytes) VALUES($1,true,4000)",
    )
    .bind(global.scope.binding_id)
    .execute(&f.pool)
    .await
    .unwrap();
    // A stored vector per theme, as on every task start after the first.
    let mut vector = vec![0.0; space.dimensions];
    vector[0] = 1.0;
    for (position, name) in ["every task", "Git"].into_iter().enumerate() {
        sqlx::query("INSERT INTO memory_rule_themes(binding_id,name,description,position) VALUES($1,$2,'synthetic',$3)")
            .bind(global.scope.binding_id).bind(name).bind(position as i32).execute(&f.pool).await.unwrap();
        sqlx::query("INSERT INTO memory_rule_theme_vectors(binding_id,name,model_space,embedding) VALUES($1,$2,$3,$4)")
            .bind(global.scope.binding_id).bind(name).bind(json!(space)).bind(&vector).execute(&f.pool).await.unwrap();
    }
    let retrieval = crate::memory::retrieval::Retrieval {
        store: f.store.clone(),
        provider: Some(Arc::new(
            crate::memory::providers::rerank::retrieval::RetrievalProvider::scoped(
                crate::memory::providers::rerank::Rerank::new(
                    f.pool.clone(),
                    AuthoritySelection::OwnedFixture,
                    f.providers.clone(),
                ),
            ),
        )),
    };
    let start = || memory_protocol::memory::retrieval::Recall {
        query: "Synthetic task start".into(),
        automatic: true,
        query_source: Some("task_start".into()),
        ..Default::default()
    };
    let before = f.fake.calls.load(Ordering::SeqCst);
    let (project, everywhere) = tokio::join!(
        retrieval.recall(&r.scope, &r.fence, start(), true),
        retrieval.recall(&global.scope, &global.fence, start(), true),
    );
    let (project, everywhere) = (project.unwrap(), everywhere.unwrap());
    // Every part had the vector it needs.
    assert_eq!(project["semantic_available"], true, "{project}");
    assert_eq!(everywhere["semantic_available"], true, "{everywhere}");
    assert_eq!(everywhere["rules_brief"]["themes"], json!(["Git"]));
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 1);
    assert_eq!(receipts(&f).await.len(), 1);
}

#[tokio::test]
async fn another_account_never_gets_the_vector() {
    let f = Fixture::new(1).await;
    let (r, space) = serving(&f).await;
    let (other, other_space) = neighbour(&f, &r, false).await;
    assert_eq!(space, other_space, "only the account differs");
    let before = f.fake.calls.load(Ordering::SeqCst);
    let query = "synthetic prompt of two accounts";
    f.providers
        .query_embedding(&r, &space, query)
        .await
        .unwrap();
    f.providers
        .query_embedding(&other, &other_space, query)
        .await
        .unwrap();
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 2);
    // Nor does either wait for the other while its call is in flight.
    f.fake.behavior.store(3, Ordering::SeqCst);
    let query = "synthetic prompt of two accounts, together";
    let both = async {
        tokio::join!(
            f.providers.query_embedding(&r, &space, query),
            f.providers.query_embedding(&other, &other_space, query)
        )
    };
    let reply = async {
        // Both requests are out before either is answered.
        while f.fake.calls.load(Ordering::SeqCst) < before + 4 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        loop {
            f.fake.release.notify_one();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let (a, b) = tokio::time::timeout(LIMIT, async {
        tokio::select! { both = both => both, () = reply => unreachable!() }
    })
    .await
    .unwrap();
    a.unwrap();
    b.unwrap();
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 4);
    let used = receipts(&f).await;
    for binding in [r.scope.binding_id, other.scope.binding_id] {
        assert_eq!(used.iter().filter(|u| u.0 == binding).count(), 2);
    }
}

#[tokio::test]
async fn a_cancelled_or_failed_first_caller_leaves_the_second_its_own_call() {
    let f = Fixture::new(1).await;
    let (r, space) = serving(&f).await;
    let (global, global_space) = neighbour(&f, &r, true).await;
    let before = f.fake.calls.load(Ordering::SeqCst);
    f.fake.behavior.store(3, Ordering::SeqCst);
    let query = "synthetic prompt with a cancelled caller";
    let first = tokio::spawn({
        let (providers, r, space) = (f.providers.clone(), r.clone(), space.clone());
        async move { providers.query_embedding(&r, &space, query).await }
    });
    f.fake.started.notified().await;
    let second = f.providers.query_embedding(&global, &global_space, query);
    let cancel = async {
        tokio::time::sleep(SETTLED).await;
        assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 1);
        first.abort();
        f.fake.started.notified().await;
        f.fake.release.notify_one();
    };
    let (second, ()) = tokio::time::timeout(LIMIT, async { tokio::join!(second, cancel) })
        .await
        .unwrap();
    assert_eq!(second.unwrap().space, global_space);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 2);
    let used = receipts(&f).await;
    assert_eq!(used.len(), 2, "each request that was sent has its own row");
    assert_eq!(used[1], (global.scope.binding_id, "succeeded".into()));

    // A failed call is not shared either: both lookups report their own.
    f.fake.behavior.store(2, Ordering::SeqCst);
    let query = "synthetic prompt with a failing provider";
    let (one, two) = tokio::join!(
        f.providers.query_embedding(&r, &space, query),
        f.providers.query_embedding(&global, &global_space, query)
    );
    assert_eq!(one.unwrap_err(), ProviderError::Unknown);
    assert_eq!(two.unwrap_err(), ProviderError::Unknown);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 4);
}

#[tokio::test]
async fn a_waiting_or_late_lookup_still_needs_its_own_permission() {
    let f = Fixture::new(1).await;
    let (r, space) = serving(&f).await;
    let (global, global_space) = neighbour(&f, &r, true).await;
    let before = f.fake.calls.load(Ordering::SeqCst);
    f.fake.behavior.store(3, Ordering::SeqCst);
    let query = "synthetic prompt under one restriction";
    let first = f.providers.query_embedding(&r, &space, query);
    let second = async {
        f.fake.started.notified().await;
        let waiting = f.providers.query_embedding(&global, &global_space, query);
        let restrict = async {
            tokio::time::sleep(SETTLED).await;
            sqlx::query(
                "UPDATE memory_retrieval_config SET cloud_allowed=false WHERE binding_id=$1",
            )
            .bind(global.scope.binding_id)
            .execute(&f.pool)
            .await
            .unwrap();
        };
        let (refused, ()) = tokio::join!(waiting, restrict);
        // It ended while the shared call was still unanswered.
        f.fake.release.notify_one();
        refused
    };
    let (first, refused) = tokio::time::timeout(LIMIT, async { tokio::join!(first, second) })
        .await
        .unwrap();
    first.expect("another lookup's restriction does not stop this one");
    assert!(matches!(
        refused,
        Err(ProviderError::Conflict | ProviderError::Cancelled)
    ));
    // The finished vector is there now; the restricted scope still may not use it.
    assert!(f
        .providers
        .query_embedding(&global, &global_space, query)
        .await
        .is_err());
    // Nor may a project whose own provider policy refuses this query.
    let mut restricted = r.clone();
    restricted.scope.sensitivities = vec!["normal".into(), "sensitive".into()];
    assert!(f
        .providers
        .query_embedding(&restricted, &space, query)
        .await
        .is_err());
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), before + 1);
}

/// The first caller holds only its own scope's policies. Closing the waiting
/// project's policy meanwhile must refuse the answer to that project.
#[tokio::test]
async fn a_policy_closed_while_waiting_refuses_the_shared_vector() {
    let f = Fixture::new(1).await;
    let (r, space) = serving(&f).await;
    let (global, global_space) = neighbour(&f, &r, true).await;
    let before = f.fake.calls.load(Ordering::SeqCst);
    let cases = [
        ("endpoint removed", json!({"endpoints":[]})),
        ("region removed", json!({"regions":[]})),
        ("cloud turned off", json!({"cloud_allowed":false})),
        ("sensitivity removed", json!({"sensitivities":[]})),
    ];
    for (sent, (case, closed)) in cases.into_iter().enumerate() {
        f.fake.behavior.store(3, Ordering::SeqCst);
        let query = format!("synthetic prompt, {case}");
        let first = f.providers.query_embedding(&global, &global_space, &query);
        let second = async {
            f.fake.started.notified().await;
            let waiting = f.providers.query_embedding(&r, &space, &query);
            let close = async {
                while !f.providers.query_waits() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                let open: Value = sqlx::query_scalar(
                    "SELECT policy FROM memory_provider_policies WHERE scope_id=$1",
                )
                .bind(r.scope.binding_id)
                .fetch_one(&f.pool)
                .await
                .unwrap();
                sqlx::query("UPDATE memory_provider_policies SET policy=policy||$2,revision=revision+1 WHERE scope_id=$1")
                    .bind(r.scope.binding_id)
                    .bind(closed)
                    .execute(&f.pool)
                    .await
                    .unwrap();
                f.fake.release.notify_one();
                open
            };
            tokio::join!(waiting, close)
        };
        let (first, (refused, open)) =
            tokio::time::timeout(LIMIT, async { tokio::join!(first, second) })
                .await
                .unwrap();
        first.unwrap_or_else(|e| panic!("{case}: the other scope is still allowed: {e}"));
        assert_eq!(refused.err(), Some(ProviderError::Denied), "{case}");
        assert_eq!(
            f.fake.calls.load(Ordering::SeqCst),
            before + sent + 1,
            "{case}"
        );
        // Opened again, the same project may use the same vector.
        sqlx::query(
            "UPDATE memory_provider_policies SET policy=$2,revision=revision+1 WHERE scope_id=$1",
        )
        .bind(r.scope.binding_id)
        .bind(open)
        .execute(&f.pool)
        .await
        .unwrap();
        f.providers
            .query_embedding(&r, &space, &query)
            .await
            .unwrap_or_else(|e| panic!("{case}: {e}"));
        assert_eq!(
            f.fake.calls.load(Ordering::SeqCst),
            before + sent + 1,
            "{case}"
        );
    }
}

/// A refused call frees no slot, so it wakes no waiting lookup.
#[tokio::test]
async fn an_embedding_refused_for_a_full_limit_wakes_no_other_lookup() {
    let f = Fixture::new(1).await;
    let (mut r, space) = serving(&f).await;
    // A replay is refused at once, without the pauses of a lookup.
    r.purpose = Purpose::Replay;
    let before = f.fake.calls.load(Ordering::SeqCst);
    // The account's only slot is taken by a call of another lookup.
    sqlx::query("UPDATE memory_provider_policies SET policy=jsonb_set(policy,'{limits,concurrency}','1') WHERE tenant_id=$1")
        .bind(f.scope.tenant_id).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_provider_usage(id,tenant_id,binding_id,actor_id,surface,assignment_revision,assignment,state,purpose,requests_reserved,reserved_microusd,lineages,incarnations,expires_at) VALUES($1,$2,$3,$4,'memory.rerank',1,'{}','dispatched','recall',1,0,'{}','{}',clock_timestamp()+interval '10 minutes')")
        .bind(Uuid::new_v4()).bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(f.scope.actor_id)
        .execute(&f.pool).await.unwrap();
    let until = tokio::time::Instant::now() + std::time::Duration::from_secs(600);
    let mut waits = std::pin::pin!(f.providers.slot_freed(f.scope.tenant_id, until));
    let result = tokio::select! {
        biased;
        () = &mut waits => panic!("woken without a freed slot"),
        result = f.providers.query_embedding(&r, &space, "synthetic refused prompt") => result,
    };
    // The last step of the refused call may have woken it as well.
    tokio::select! {
        biased;
        () = &mut waits => panic!("woken without a freed slot"),
        () = std::future::ready(()) => {}
    }
    assert_eq!(result.unwrap_err(), ProviderError::Busy);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), before);
}
