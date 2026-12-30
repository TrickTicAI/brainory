//! EX-47: actual admission with blocked fake providers, never live services.
use super::*;
use memory_protocol::memory::{
    jobs::{Purpose, Reference},
    settings as api,
};
use std::time::Duration;

#[tokio::test]
async fn background_reservations_leave_recall_capacity_without_raising_either_limit() {
    for limiting_scope in ["tenant", "project"] {
        let mut f = Fixture::new().await;
        for scope in ["tenant", "project"] {
            let mut p = policy();
            p.limits.concurrency = if scope == limiting_scope { 4 } else { 32 };
            p.limits.timeout_ms = 4000;
            f.ok(
                "PUT",
                "/settings/memory-budget",
                0,
                json!({"scope":scope,"policy":p}),
            )
            .await;
        }
        f.scope.capabilities.push("recall".into());
        f.scope.grant_revision = sqlx::query_scalar("UPDATE memory_facade_grants SET capabilities=$3,revision=revision+1 WHERE binding_id=$1 AND actor_id=$2 RETURNING revision")
            .bind(f.scope.binding_id).bind(f.scope.actor_id).bind(&f.scope.capabilities)
            .fetch_one(&f.pool).await.unwrap();
        let revision = f.draft(f.assignment()).await;
        let reference = Reference {
            scope: f.scope.clone(),
            fence: f.fence.clone(),
            purpose: Purpose::Learning,
            egress_revision: 1,
            workspace_id: None,
            observation_id: None,
            sources: vec![],
        };
        sqlx::query("INSERT INTO memory_job_egress(binding_id,model_allowed,cloud_allowed) VALUES($1,true,true)")
            .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
        // Model the worker's already-admitted dispatch boundary. Each call has
        // its own live job, reference and effect, checked by Providers::current.
        let mut effects = vec![];
        for _ in 0..4 {
            let job = Uuid::new_v4();
            let effect = Uuid::new_v4();
            sqlx::query("INSERT INTO memory_jobs(id,binding_id,actor_id,kind,version,request_key,reference,payload,lineages,incarnations,state,lease_until) VALUES($1,$2,$3,'memory.embedding_reindex',1,$1,$4,'null','{}','{}','running',clock_timestamp()+interval '1 minute')")
                .bind(job).bind(f.scope.binding_id).bind(f.scope.actor_id).bind(json!(reference))
                .execute(&f.pool).await.unwrap();
            sqlx::query("INSERT INTO memory_job_effects(job_id,checkpoint,effect_id,state) VALUES($1,0,$2,'dispatching')")
                .bind(job).bind(effect).execute(&f.pool).await.unwrap();
            effects.push(effect);
        }
        f.fake.behavior.store(10, Ordering::SeqCst);
        let mut calls = tokio::task::JoinSet::new();
        for effect in effects.iter().take(3).copied() {
            let service = f.service.clone();
            let reference = reference.clone();
            calls.spawn(async move {
                service
                    .invoke(
                        &Permit {
                            reference: &reference,
                            effect_id: effect,
                            internal: true,
                        },
                        Surface::Embedding,
                        revision,
                        true,
                        true,
                        &adapters::setup(Capability::Embedding),
                    )
                    .await
            });
        }
        tokio::time::timeout(Duration::from_secs(3), async {
            for _ in 0..3 {
                f.fake.entered.acquire().await.unwrap().forget();
            }
        })
        .await
        .unwrap();
        let refused = f
            .service
            .invoke(
                &Permit {
                    reference: &reference,
                    effect_id: effects[3],
                    internal: true,
                },
                Surface::Embedding,
                revision,
                true,
                true,
                &adapters::setup(Capability::Embedding),
            )
            .await;
        assert_eq!(refused, Err(Error::Busy));
        let mut interactive = reference.clone();
        interactive.purpose = Purpose::Recall;
        let service = f.service.clone();
        let r = interactive.clone();
        calls.spawn(async move {
            service
                .invoke(
                    &Permit {
                        reference: &r,
                        effect_id: Uuid::new_v4(),
                        internal: true,
                    },
                    Surface::Embedding,
                    revision,
                    true,
                    false,
                    &adapters::setup(Capability::Embedding),
                )
                .await
        });
        tokio::time::timeout(Duration::from_secs(3), f.fake.entered.acquire())
            .await
            .unwrap()
            .unwrap()
            .forget();
        assert_eq!(f.fake.calls.load(Ordering::SeqCst), 4);
        // EX-187: a lookup counts only lookups in flight. Background calls
        // fill their own share; they never take a second lookup's room.
        let service = f.service.clone();
        let r = interactive.clone();
        calls.spawn(async move {
            service
                .invoke(
                    &Permit {
                        reference: &r,
                        effect_id: Uuid::new_v4(),
                        internal: true,
                    },
                    Surface::Embedding,
                    revision,
                    true,
                    false,
                    &adapters::setup(Capability::Embedding),
                )
                .await
        });
        tokio::time::timeout(Duration::from_secs(3), f.fake.entered.acquire())
            .await
            .unwrap()
            .unwrap()
            .forget();
        assert_eq!(f.fake.calls.load(Ordering::SeqCst), 5);
        f.fake.resume.add_permits(5);
        while let Some(result) = calls.join_next().await {
            result.unwrap().unwrap();
        }
        // Refusal neither sends nor consumes the worker effect. Once capacity
        // is available, the same effect can succeed without raising a limit.
        f.fake.behavior.store(0, Ordering::SeqCst);
        f.service
            .invoke(
                &Permit {
                    reference: &reference,
                    effect_id: effects[3],
                    internal: true,
                },
                Surface::Embedding,
                revision,
                true,
                true,
                &adapters::setup(Capability::Embedding),
            )
            .await
            .unwrap();
        assert_eq!(f.fake.calls.load(Ordering::SeqCst), 6);
        let mut single = policy();
        single.limits.concurrency = 1;
        f.ok(
            "PUT",
            "/settings/memory-budget",
            1,
            json!({"scope":limiting_scope,"policy":single}),
        )
        .await;
        let next = Uuid::new_v4();
        sqlx::query("UPDATE memory_job_effects SET effect_id=$2 WHERE effect_id=$1")
            .bind(effects[3])
            .bind(next)
            .execute(&f.pool)
            .await
            .unwrap();
        f.service
            .invoke(
                &Permit {
                    reference: &reference,
                    effect_id: next,
                    internal: true,
                },
                Surface::Embedding,
                revision,
                true,
                true,
                &adapters::setup(Capability::Embedding),
            )
            .await
            .unwrap();
        assert_eq!(
            f.fake.calls.load(Ordering::SeqCst),
            7,
            "a one-slot installation must not starve background work"
        );
    }
}

#[tokio::test]
async fn thirty_two_calls_leave_service_and_worker_connections_for_other_requests() {
    let _clock = crate::memory::retrieval::timing::test_clock::pause().await;
    for worker_pool in [false, true] {
        let mut f = Fixture::new().await;
        if worker_pool {
            let pool =
                crate::memory::jobs::startup::connect_pool(f._scratch.as_ref().unwrap().url())
                    .await
                    .unwrap();
            f.pool = pool;
        }
        // Freeze reservation time only in this disposable database. Keep the
        // production pool callbacks/settings and 4-second dispatch deadline.
        // pg_catalog is explicit and last so unqualified runtime clock calls
        // resolve to this test clock; production has no such schema.
        sqlx::raw_sql(
            "CREATE SCHEMA memory_test_clock;
            CREATE TABLE memory_test_clock.clock AS SELECT pg_catalog.clock_timestamp() AS t;
            CREATE FUNCTION memory_test_clock.clock_timestamp() RETURNS timestamptz
            LANGUAGE sql VOLATILE AS 'SELECT t FROM memory_test_clock.clock';
            CREATE FUNCTION memory_test_clock.statement_timestamp() RETURNS timestamptz
            LANGUAGE sql STABLE AS 'SELECT t FROM memory_test_clock.clock';",
        )
        .execute(&f.pool)
        .await
        .unwrap();
        let options = (*f.pool.connect_options())
            .clone()
            .options([("search_path", "memory_test_clock,public,pg_catalog")]);
        f.pool = f
            .pool
            .options()
            .clone()
            .connect_with(options)
            .await
            .unwrap();
        let mut adapters: BTreeMap<String, Arc<dyn adapters::Adapter>> = BTreeMap::new();
        adapters.insert("fixture".into(), f.fake.clone());
        f.service = Providers::new(
            f.pool.clone(),
            AuthoritySelection::OwnedFixture,
            Arc::new(Custody::fixture()),
            adapters,
        );
        let frozen: bool = sqlx::query_scalar(
            "SELECT clock_timestamp() = t AND statement_timestamp() = t FROM memory_test_clock.clock",
        )
        .fetch_one(&f.pool)
        .await
        .unwrap();
        assert!(frozen);
        let mut p = policy();
        p.limits.concurrency = crate::db::PROVIDER_CALL_CEILING;
        p.limits.requests_per_hour = 100_000;
        p.limits.timeout_ms = 4000;
        for scope in ["tenant", "project"] {
            f.ok(
                "PUT",
                "/settings/memory-budget",
                0,
                json!({"scope":scope,"policy":p}),
            )
            .await;
        }
        // This fixture normally has only model-management grants; load calls
        // use recall's real admission/cancellation fences.
        f.scope.capabilities.push("recall".into());
        f.scope.grant_revision = sqlx::query_scalar("UPDATE memory_facade_grants SET capabilities=$3,revision=revision+1 WHERE binding_id=$1 AND actor_id=$2 RETURNING revision")
            .bind(f.scope.binding_id).bind(f.scope.actor_id).bind(&f.scope.capabilities)
            .fetch_one(&f.pool).await.unwrap();
        let revision = f.draft(f.assignment()).await;
        f.fake.behavior.store(10, Ordering::SeqCst);
        let reference = Reference {
            scope: f.scope.clone(),
            fence: f.fence.clone(),
            purpose: Purpose::Recall,
            egress_revision: 1,
            workspace_id: None,
            observation_id: None,
            sources: vec![],
        };
        // Pool capacity is the subject here, not creating connections during
        // a 32-call burst. Establish them before starting the held providers.
        // Virtual time and the disposable reservation clock isolate capacity
        // from host setup latency; production deadline settings stay intact.
        let mut warm = Vec::new();
        for _ in 0..f.pool.options().get_max_connections() {
            warm.push(f.pool.acquire().await.unwrap());
        }
        drop(warm);
        let mut calls = tokio::task::JoinSet::new();
        // Establish each held call before admitting the next. Admission takes
        // the tenant budget lock exclusively; a burst makes this pool-capacity
        // test depend on the worker's one-second lock wait under suite load.
        // All 32 calls must still be live together. Virtual time stays fixed
        // through admission: host load is not a simulated provider delay.
        let entered = tokio::time::timeout(Duration::from_secs(3), async {
            for _ in 0..crate::db::PROVIDER_CALL_CEILING {
                let service = f.service.clone();
                let reference = reference.clone();
                calls.spawn(async move {
                    service
                        .invoke(
                            &Permit {
                                reference: &reference,
                                effect_id: Uuid::new_v4(),
                                internal: true,
                            },
                            Surface::Embedding,
                            revision,
                            true,
                            false,
                            &adapters::setup(Capability::Embedding),
                        )
                        .await
                });
                tokio::select! {
                    permit = f.fake.entered.acquire() => permit.unwrap().forget(),
                    ended = calls.join_next() => panic!("call ended before release (worker_pool={worker_pool}): {ended:?}"),
                }
            }
        }).await;
        assert!(
            entered.is_ok(),
            "only {} providers entered (worker_pool={worker_pool}); pool size={} idle={}",
            f.fake.calls.load(Ordering::SeqCst),
            f.pool.size(),
            f.pool.num_idle()
        );
        let inflight: i64 = tokio::time::timeout(
            Duration::from_secs(1),
            sqlx::query_scalar(
                "SELECT count(*) FROM memory_provider_usage WHERE state='dispatched'",
            )
            .fetch_one(&f.pool),
        )
        .await
        .expect("ordinary database requests must not wait for provider completion")
        .unwrap();
        assert_eq!(inflight, 32);
        let excess = Permit {
            reference: &reference,
            effect_id: Uuid::new_v4(),
            internal: true,
        };
        let input = adapters::setup(Capability::Embedding);
        let refused = tokio::select! {
            reply = f.service.invoke(&excess, Surface::Embedding, revision, true, false, &input) => reply,
            _ = f.fake.entered.acquire() => panic!("the 33rd call reached the held provider"),
        };
        assert_eq!(refused, Err(Error::Busy));
        let usage: api::Usage = f.account_ok("GET", "/usage?days=1", 0, Value::Null).await;
        assert_eq!(usage.rows[0].concurrency_refusals, 1);
        f.fake.resume.add_permits(32);
        while let Some(result) = calls.join_next().await {
            result.unwrap().unwrap();
        }
        assert_eq!(f.fake.calls.load(Ordering::SeqCst), 32);
    }
}

#[tokio::test]
async fn hourly_refusals_count_each_attempt_without_charging_or_poisoning_effect() {
    let f = Fixture::new().await;
    let mut p = policy();
    p.limits.requests_per_hour = 0;
    for scope in ["tenant", "project"] {
        f.ok(
            "PUT",
            "/settings/memory-budget",
            0,
            json!({"scope":scope,"policy":p}),
        )
        .await;
    }
    let revision = f.draft(f.assignment()).await;
    for _ in 0..3 {
        assert_eq!(f.test(revision).await["state"], "quota");
    }
    let usage: api::Usage = f.account_ok("GET", "/usage?days=1", 0, Value::Null).await;
    assert_eq!(usage.rows.len(), 1);
    assert_eq!(usage.rows[0].hourly_refusals, 3);
    assert_eq!(usage.rows[0].calls, 0);
    assert_eq!(usage.rows[0].unknown_cost_calls, 0);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 0);
    let other = Fixture::seed(f.pool.clone(), f.fake.clone(), None).await;
    let usage: api::Usage = other.account_ok("GET", "/usage", 0, Value::Null).await;
    assert!(usage.rows.is_empty());
    sqlx::query("UPDATE memory_provider_limit_refusals SET day=day-1")
        .execute(&f.pool)
        .await
        .unwrap();
    let today: api::Usage = f.account_ok("GET", "/usage?days=1", 0, Value::Null).await;
    assert!(today.rows.is_empty());
    let yesterday: api::Usage = f.account_ok("GET", "/usage?days=2", 0, Value::Null).await;
    assert_eq!(yesterday.rows[0].hourly_refusals, 3);
}

/// Returns once this many sessions of the test's own database wait for a lock.
async fn lock_waiters(pool: &PgPool, expected: i64) {
    for _ in 0..12_000 {
        let waiting: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock'")
            .fetch_one(pool).await.unwrap();
        if waiting == expected {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{expected} sessions never waited for a lock");
}

/// EX-301: a limit change that takes a project's row before the account's ends
/// in a deadlock with a lookup, which holds the account's and needs the project's.
#[tokio::test]
async fn a_limit_change_and_a_lookup_lock_the_policy_rows_in_one_order() {
    let f = Fixture::new().await;
    // This row sorts before every account id.
    let (tenant, project) = (f.scope.tenant_id, Uuid::from_u128(1));
    for scope in [tenant, project] {
        sqlx::query(
            "INSERT INTO memory_provider_policies(tenant_id,scope_id,policy) VALUES($1,$2,$3)",
        )
        .bind(tenant)
        .bind(scope)
        .bind(json!(policy()))
        .execute(&f.pool)
        .await
        .unwrap();
    }
    let mut hold = f.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM memory_provider_policies WHERE scope_id=$1 FOR UPDATE")
        .bind(project)
        .execute(&mut *hold)
        .await
        .unwrap();
    let mut request = f.account_request("POST", "/limits/upgrade", 0, json!({}));
    request.scope = f.tenant_scope.clone().unwrap();
    let (change, lookup, ()) = tokio::join!(
        f.service.dispatch(request),
        async {
            lock_waiters(&f.pool, 1).await;
            let mut tx = f.pool.begin().await.unwrap();
            let rows = policy::shared(&mut tx, tenant, &[tenant, project]).await;
            tx.commit().await.unwrap();
            rows.map(|rows| rows.len())
        },
        async {
            lock_waiters(&f.pool, 2).await;
            hold.commit().await.unwrap();
        }
    );
    assert_eq!(lookup, Ok(2));
    assert_eq!(change.status, 200, "{}", change.body);
}

/// EX-301: every lock of more than one policy row takes them in one order,
/// whatever order the caller names them in. Whoever waits for a row holds none
/// that comes after it.
async fn policy_rows_are_locked_in_one_order(generation: bool) {
    let f = Fixture::new().await;
    let tenant = f.scope.tenant_id;
    // Sorts before every account id, but is locked after it.
    let (first, second) = (Uuid::from_u128(1), Uuid::from_u128(2));
    for scope in [tenant, first, second] {
        sqlx::query(
            "INSERT INTO memory_provider_policies(tenant_id,scope_id,policy) VALUES($1,$2,$3)",
        )
        .bind(tenant)
        .bind(scope)
        .bind(json!(policy()))
        .execute(&f.pool)
        .await
        .unwrap();
    }
    let snapshots: Vec<(Uuid, i64, Value)> = sqlx::query_as("SELECT scope_id,revision,policy FROM memory_provider_policies WHERE tenant_id=$1 ORDER BY scope_id=$1,scope_id DESC")
        .bind(tenant).fetch_all(&f.pool).await.unwrap();
    let asked: Vec<Uuid> = snapshots.iter().map(|row| row.0).collect();
    assert_eq!(asked, [second, first, tenant]);
    let Assignment::Model { selection: model } =
        serde_json::from_value(json!(f.assignment())).unwrap()
    else {
        panic!("a model assignment")
    };
    for (held, after) in [(tenant, vec![first, second]), (first, vec![second])] {
        let mut hold = f.pool.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM memory_provider_policies WHERE scope_id=$1 FOR UPDATE")
            .bind(held)
            .execute(&mut *hold)
            .await
            .unwrap();
        tokio::join!(
            async {
                if generation {
                    // There is no such assignment; only the locks matter.
                    let _ = f
                        .service
                        .generation_configuration(&f.scope, Surface::Distill, 1, &model, &snapshots)
                        .await;
                } else {
                    let mut tx = f.pool.begin().await.unwrap();
                    policy::shared(&mut tx, tenant, &asked).await.unwrap();
                }
            },
            async {
                lock_waiters(&f.pool, 1).await;
                let free = sqlx::query("SELECT 1 FROM memory_provider_policies WHERE scope_id=ANY($1) FOR UPDATE NOWAIT")
                        .bind(&after).execute(&f.pool).await;
                hold.commit().await.unwrap();
                assert!(free.is_ok(), "{free:?}");
            }
        );
    }
}

#[tokio::test]
async fn a_lookup_locks_the_policy_rows_in_the_one_order() {
    policy_rows_are_locked_in_one_order(false).await;
}
#[tokio::test]
async fn a_generation_check_locks_the_policy_rows_in_the_one_order() {
    policy_rows_are_locked_in_one_order(true).await;
}

#[tokio::test]
async fn owner_upgrade_is_account_wide_preserves_spend_and_is_rerunnable() {
    let f = Fixture::new().await;
    f.policies(true).await;
    let g = Fixture::seed(f.pool.clone(), f.fake.clone(), Some(f.scope.tenant_id)).await;
    g.policies(false).await;
    let other = Fixture::seed(f.pool.clone(), f.fake.clone(), None).await;
    other.policies(true).await;
    // Only the account-wide owner binding may change limits.
    assert_eq!(
        f.account_call("POST", "/limits/upgrade", 0, json!({}))
            .await
            .status,
        403
    );
    let mut request = f.account_request("POST", "/limits/upgrade", 0, json!({}));
    request.scope = f.tenant_scope.clone().unwrap();
    let result = f.service.dispatch(request.clone()).await;
    assert_eq!(result.status, 200, "{}", result.body);
    assert_eq!(result.body["contract"], api::CONTRACT);
    assert_eq!(result.body["changed"], 3);
    assert_eq!(f.service.dispatch(request.clone()).await.body, result.body);
    request.idempotency_key = Some(Uuid::new_v4().to_string());
    let again = f.service.dispatch(request).await;
    assert_eq!(again.body["changed"], 0);
    let policies: Vec<Value> =
        sqlx::query_scalar("SELECT policy FROM memory_provider_policies WHERE tenant_id=$1")
            .bind(f.scope.tenant_id)
            .fetch_all(&f.pool)
            .await
            .unwrap();
    let mut expected = policy();
    expected.limits.concurrency = 32;
    expected.limits.requests_per_hour = 100_000;
    for p in policies {
        assert_eq!(p, serde_json::to_value(&expected).unwrap());
    }
    let untouched: Vec<Value> =
        sqlx::query_scalar("SELECT policy FROM memory_provider_policies WHERE tenant_id=$1")
            .bind(other.scope.tenant_id)
            .fetch_all(&f.pool)
            .await
            .unwrap();
    for p in untouched {
        assert_eq!(p, serde_json::to_value(policy()).unwrap());
    }
    let history: api::History = f.account_ok("GET", "/history", 0, Value::Null).await;
    assert_eq!(history.items.len(), 1);
    assert_eq!(history.items[0].kind, "limits");
    assert_eq!(history.items[0].detail["changed"], 3);
}

#[test]
fn starting_policy_accepts_thirty_two_and_rejects_a_higher_ceiling() {
    let mut policy = super::super::policy::starting();
    assert_eq!(policy.limits.concurrency, 32);
    assert!(super::super::policy::validate(&policy).is_ok());
    policy.limits.concurrency = 33;
    assert_eq!(super::super::policy::validate(&policy), Err(Error::Invalid));
}

#[tokio::test]
async fn recall_waits_for_local_capacity_without_an_extra_dispatch_or_reservation() {
    let mut f = Fixture::new().await;
    let mut p = policy();
    p.limits.concurrency = 1;
    p.limits.timeout_ms = 4000;
    for scope in ["tenant", "project"] {
        f.ok(
            "PUT",
            "/settings/memory-budget",
            0,
            json!({"scope":scope,"policy":p}),
        )
        .await;
    }
    let revision = f.draft(f.assignment()).await;
    assert_eq!(f.test(revision).await["verified"], true);
    f.ok(
        "PATCH",
        "/settings/model-surfaces/memory.embedding/assignment",
        revision,
        json!({"action":"apply"}),
    )
    .await;
    let revision: i64 = sqlx::query_scalar("SELECT active_revision FROM memory_provider_assignments WHERE binding_id=$1 AND surface='memory.embedding'")
        .bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
    f.scope.capabilities.push("recall".into());
    f.scope.grant_revision = sqlx::query_scalar("UPDATE memory_facade_grants SET capabilities=$3,revision=revision+1 WHERE binding_id=$1 AND actor_id=$2 RETURNING revision")
        .bind(f.scope.binding_id).bind(f.scope.actor_id).bind(&f.scope.capabilities).fetch_one(&f.pool).await.unwrap();
    let reference = Reference {
        scope: f.scope.clone(),
        fence: f.fence.clone(),
        purpose: Purpose::Recall,
        egress_revision: 1,
        workspace_id: None,
        observation_id: None,
        sources: vec![],
    };
    f.fake.behavior.store(10, Ordering::SeqCst);
    let service = f.service.clone();
    let first_reference = reference.clone();
    let first = tokio::spawn(async move {
        service
            .invoke(
                &Permit {
                    reference: &first_reference,
                    effect_id: Uuid::new_v4(),
                    internal: true,
                },
                Surface::Embedding,
                revision,
                false,
                false,
                &adapters::setup(Capability::Embedding),
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(3), f.fake.entered.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    let calls = f.fake.calls.load(Ordering::SeqCst);
    let effect = Uuid::new_v4();
    let permit = Permit {
        reference: &reference,
        effect_id: effect,
        internal: true,
    };
    let input = adapters::setup(Capability::Embedding);
    let second = f
        .service
        .invoke(&permit, Surface::Embedding, revision, false, false, &input);
    let release = async {
        loop {
            let refused: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_provider_limit_refusals WHERE binding_id=$1 AND reason='concurrency')")
                .bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
            if refused {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        f.fake.resume.add_permits(1);
        f.fake.entered.acquire().await.unwrap().forget();
        f.fake.resume.add_permits(1);
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(second, release)
    })
    .await
    .unwrap();
    result.unwrap();
    first.await.unwrap().unwrap();
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls + 1);
    let receipts: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_provider_usage WHERE id=$1 AND state='succeeded' AND attempts=1")
        .bind(effect).fetch_one(&f.pool).await.unwrap();
    assert_eq!(receipts, 1);

    // Persistent saturation is still Busy after exactly three retries. It must
    // neither dispatch nor leave a reservation for the refused effect.
    let service = f.service.clone();
    let held_reference = reference.clone();
    let held = tokio::spawn(async move {
        service
            .invoke(
                &Permit {
                    reference: &held_reference,
                    effect_id: Uuid::new_v4(),
                    internal: true,
                },
                Surface::Embedding,
                revision,
                false,
                false,
                &adapters::setup(Capability::Embedding),
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(3), f.fake.entered.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    let before: i64 = sqlx::query_scalar("SELECT coalesce(sum(refusals),0)::bigint FROM memory_provider_limit_refusals WHERE binding_id=$1")
        .bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
    let refused_effect = Uuid::new_v4();
    let calls = f.fake.calls.load(Ordering::SeqCst);
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        f.service.invoke(
            &Permit {
                reference: &reference,
                effect_id: refused_effect,
                internal: true,
            },
            Surface::Embedding,
            revision,
            false,
            false,
            &input,
        ),
    )
    .await
    .unwrap();
    assert_eq!(result, Err(Error::Busy));
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls);
    let after: i64 = sqlx::query_scalar("SELECT coalesce(sum(refusals),0)::bigint FROM memory_provider_limit_refusals WHERE binding_id=$1")
        .bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
    assert_eq!(after - before, 4);
    let receipts: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_provider_usage WHERE id=$1")
            .bind(refused_effect)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(receipts, 0);
    f.fake.resume.add_permits(1);
    held.await.unwrap().unwrap();
}

/// EX-298: admission decides from the account's count alone while that fits
/// the project's limit. When it does not, only the project's own calls count.
#[tokio::test]
async fn another_projects_calls_never_fill_this_projects_limit() {
    let mut f = Fixture::new().await;
    for (scope, concurrency) in [("tenant", 32), ("project", 1)] {
        let mut p = policy();
        p.limits.concurrency = concurrency;
        f.ok(
            "PUT",
            "/settings/memory-budget",
            0,
            json!({"scope":scope,"policy":p}),
        )
        .await;
    }
    f.scope.capabilities.push("recall".into());
    f.scope.grant_revision = sqlx::query_scalar("UPDATE memory_facade_grants SET capabilities=$3,revision=revision+1 WHERE binding_id=$1 AND actor_id=$2 RETURNING revision")
        .bind(f.scope.binding_id).bind(f.scope.actor_id).bind(&f.scope.capabilities)
        .fetch_one(&f.pool).await.unwrap();
    let revision = f.draft(f.assignment()).await;
    let reference = Reference {
        scope: f.scope.clone(),
        fence: f.fence.clone(),
        purpose: Purpose::Recall,
        egress_revision: 1,
        workspace_id: None,
        observation_id: None,
        sources: vec![],
    };
    let other = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_facade_bindings SELECT (jsonb_populate_record(b,$2)).* FROM memory_facade_bindings b WHERE id=$1")
        .bind(f.scope.binding_id)
        .bind(json!({"id":other,"upstream_project_id":"another-project","repository_id":Uuid::new_v4()}))
        .execute(&f.pool).await.unwrap();
    let in_flight = |binding: Uuid| {
        sqlx::query("INSERT INTO memory_provider_usage(id,tenant_id,binding_id,actor_id,surface,assignment_revision,assignment,state,purpose,requests_reserved,reserved_microusd,lineages,incarnations,expires_at) VALUES(gen_random_uuid(),$1,$2,$3,'memory.embedding',1,'{}','dispatched','recall',1,0,'{}','{}',clock_timestamp()+interval '1 hour')")
            .bind(f.scope.tenant_id).bind(binding).bind(f.scope.actor_id).execute(&f.pool)
    };
    let call = || async {
        f.service
            .invoke(
                &Permit {
                    reference: &reference,
                    effect_id: Uuid::new_v4(),
                    internal: true,
                },
                Surface::Embedding,
                revision,
                true,
                false,
                &adapters::setup(Capability::Embedding),
            )
            .await
    };
    for _ in 0..3 {
        in_flight(other).await.unwrap();
    }
    call().await.unwrap();
    in_flight(f.scope.binding_id).await.unwrap();
    assert_eq!(call().await, Err(Error::Busy));
}

/// One project that may send `hourly` requests, in an account that may send
/// more. The first reference is admitted as a lookup, the second in the same
/// way as background calls.
async fn lookup_and_background(f: &mut Fixture, hourly: u32) -> (i64, [Reference; 2]) {
    for (scope, requests) in [("tenant", 100), ("project", hourly)] {
        let mut p = policy();
        p.limits.requests_per_hour = requests;
        p.limits.max_attempts = 1;
        f.ok(
            "PUT",
            "/settings/memory-budget",
            0,
            json!({"scope":scope,"policy":p}),
        )
        .await;
    }
    f.scope.capabilities.push("recall".into());
    f.scope.grant_revision = sqlx::query_scalar("UPDATE memory_facade_grants SET capabilities=$3,revision=revision+1 WHERE binding_id=$1 AND actor_id=$2 RETURNING revision")
        .bind(f.scope.binding_id).bind(f.scope.actor_id).bind(&f.scope.capabilities)
        .fetch_one(&f.pool).await.unwrap();
    let revision = f.draft(f.assignment()).await;
    let reference = |purpose| Reference {
        scope: f.scope.clone(),
        fence: f.fence.clone(),
        purpose,
        egress_revision: 0,
        workspace_id: None,
        observation_id: None,
        sources: vec![],
    };
    (
        revision,
        [reference(Purpose::Recall), reference(Purpose::Setup)],
    )
}
fn start(
    f: &Fixture,
    revision: i64,
    reference: &Reference,
    effect_id: Uuid,
) -> tokio::task::JoinHandle<Result<Value>> {
    let (service, reference) = (f.service.clone(), reference.clone());
    tokio::spawn(async move {
        let permit = Permit {
            reference: &reference,
            effect_id,
            internal: true,
        };
        let input = adapters::setup(Capability::Embedding);
        service
            .invoke(&permit, Surface::Embedding, revision, true, false, &input)
            .await
    })
}
async fn session(tx: &mut sqlx::Transaction<'static, sqlx::Postgres>) -> i32 {
    sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut **tx)
        .await
        .unwrap()
}
/// Until this many sessions wait behind `pid`, or the call ended without.
async fn waits(
    f: &Fixture,
    pid: i32,
    sessions: i64,
    call: &tokio::task::JoinHandle<Result<Value>>,
) {
    while !call.is_finished() && crate::db::scratch::waiting_behind(&f.pool, pid).await < sessions {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// EX-298: a lookup and a background call keep separate admission queues but
/// share the hourly limits. Only one of them gets the last request.
#[tokio::test]
async fn a_lookup_and_a_background_call_cannot_both_take_the_last_hourly_request() {
    let f = Fixture::new().await;
    for (case, first, second) in [("lookup first", 0, 1), ("background first", 1, 0)] {
        let mut f = Fixture::seed(f.pool.clone(), f.fake.clone(), None).await;
        let (revision, references) = lookup_and_background(&mut f, 1).await;
        // The first caller has counted and cannot finish its reservation: this
        // uncommitted row has its ID. The second one comes in at that moment.
        let effect = Uuid::new_v4();
        let mut held = f.pool.begin().await.unwrap();
        let pid = session(&mut held).await;
        sqlx::query("INSERT INTO memory_provider_usage(id,tenant_id,binding_id,actor_id,surface,assignment_revision,assignment,state,purpose,requests_reserved,reserved_microusd,lineages,incarnations,expires_at) VALUES($1,$2,$3,$4,'memory.embedding',1,'{}','reserved','recall',1,0,'{}','{}',clock_timestamp())")
            .bind(effect).bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(f.scope.actor_id)
            .execute(&mut *held).await.unwrap();
        let one = start(&f, revision, &references[first], effect);
        waits(&f, pid, 1, &one).await;
        let two = start(&f, revision, &references[second], Uuid::new_v4());
        waits(&f, pid, 2, &two).await;
        held.rollback().await.unwrap();
        let (_, two) = (one.await.unwrap(), two.await.unwrap());
        let reserved: i64 = sqlx::query_scalar("SELECT coalesce(sum(requests_reserved),0)::bigint FROM memory_provider_usage WHERE binding_id=$1")
            .bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
        assert_eq!(reserved, 1, "{case}");
        assert_eq!(two, Err(Error::Quota), "{case}");
    }
}

/// EX-298: the wait for the reservation lock may outlast a grant. The caller
/// then takes nothing from the hour, because it can never send.
#[tokio::test]
async fn a_caller_revoked_while_it_waits_reserves_nothing() {
    let f = Fixture::new().await;
    for (case, kind) in [("lookup", 0), ("background", 1)] {
        let mut f = Fixture::seed(f.pool.clone(), f.fake.clone(), None).await;
        let (revision, references) = lookup_and_background(&mut f, 1).await;
        let mut held = f.pool.begin().await.unwrap();
        let pid = session(&mut held).await;
        super::super::budget::serialize(
            &mut held,
            super::super::admission_lock(f.scope.tenant_id, true),
        )
        .await
        .unwrap();
        let call = start(&f, revision, &references[kind], Uuid::new_v4());
        waits(&f, pid, 1, &call).await;
        assert!(!call.is_finished(), "{case}: every caller takes this lock");
        sqlx::query("UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE binding_id=$1 AND actor_id=$2")
            .bind(f.scope.binding_id).bind(f.scope.actor_id).execute(&f.pool).await.unwrap();
        held.rollback().await.unwrap();
        assert_eq!(call.await.unwrap(), Err(Error::Cancelled), "{case}");
        let reserved: i64 =
            sqlx::query_scalar("SELECT count(*) FROM memory_provider_usage WHERE binding_id=$1")
                .bind(f.scope.binding_id)
                .fetch_one(&f.pool)
                .await
                .unwrap();
        assert_eq!(reserved, 0, "{case}");
    }
}

/// EX-298: the counts under the lock can outlast a grant too. Whether the
/// caller would then reserve or be refused, it leaves no trace of a call.
#[tokio::test]
async fn a_grant_that_expires_during_the_counts_reserves_nothing() {
    let f = Fixture::new().await;
    let mut wrong = Vec::new();
    for (case, kind, hourly) in [
        ("lookup", 0, 1),
        ("background", 1, 1),
        ("refused lookup", 0, 0),
    ] {
        let mut f = Fixture::seed(f.pool.clone(), f.fake.clone(), None).await;
        let (revision, references) = lookup_and_background(&mut f, 1).await;
        if hourly == 0 {
            sqlx::query("INSERT INTO memory_provider_usage(id,tenant_id,binding_id,actor_id,surface,assignment_revision,assignment,state,purpose,requests_reserved,reserved_microusd,lineages,incarnations,expires_at) VALUES(gen_random_uuid(),$1,$2,gen_random_uuid(),'memory.embedding',1,'{}','succeeded','recall',1,0,'{}','{}',clock_timestamp())")
                .bind(f.scope.tenant_id).bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
        }
        // The counts read this table last, after the lock and every other read.
        let mut held = f.pool.begin().await.unwrap();
        let pid = session(&mut held).await;
        sqlx::query("LOCK TABLE memory_jev_usage IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *held)
            .await
            .unwrap();
        let call = start(&f, revision, &references[kind], Uuid::new_v4());
        waits(&f, pid, 1, &call).await;
        assert!(
            !call.is_finished(),
            "{case}: every caller counts this table"
        );
        sqlx::query("UPDATE memory_facade_grants SET expires_at=clock_timestamp() WHERE binding_id=$1 AND actor_id=$2")
            .bind(f.scope.binding_id).bind(f.scope.actor_id).execute(&f.pool).await.unwrap();
        held.rollback().await.unwrap();
        let answer = call.await.unwrap();
        let traces: i64 = sqlx::query_scalar("SELECT (SELECT count(*) FROM memory_provider_usage WHERE binding_id=$1 AND actor_id=$2)+(SELECT count(*) FROM memory_provider_limit_refusals WHERE binding_id=$1)")
            .bind(f.scope.binding_id).bind(f.scope.actor_id).fetch_one(&f.pool).await.unwrap();
        if (&answer, traces) != (&Err(Error::Cancelled), 0) {
            wrong.push((case, answer, traces));
        }
    }
    assert_eq!(wrong, []);
}

/// EX-298: the answer of an earlier effect is returned under the reservation
/// lock. Other callers can hold every other connection while they wait for that
/// lock, so this one must finish on the connection it has.
#[tokio::test]
async fn a_repeated_effect_needs_no_second_connection_under_the_reservation_lock() {
    let mut f = Fixture::new().await;
    let (revision, references) = lookup_and_background(&mut f, 100).await;
    let only = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with((*f.pool.connect_options()).clone())
        .await
        .unwrap();
    let mut adapters: BTreeMap<String, Arc<dyn adapters::Adapter>> = BTreeMap::new();
    adapters.insert("fixture".into(), f.fake.clone());
    let one_connection = Providers::new(
        only,
        AuthoritySelection::OwnedFixture,
        Arc::new(Custody::fixture()),
        adapters,
    );
    for reference in &references {
        let effect = Uuid::new_v4();
        let first = start(&f, revision, reference, effect).await.unwrap();
        let calls = f.fake.calls.load(Ordering::SeqCst);
        let permit = Permit {
            reference,
            effect_id: effect,
            internal: true,
        };
        let input = adapters::setup(Capability::Embedding);
        let again = one_connection
            .invoke(&permit, Surface::Embedding, revision, true, false, &input)
            .await;
        assert!(first.is_ok());
        assert_eq!(again, first, "{:?}", reference.purpose);
        assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls);
    }
}

/// EX-298: a waiting lookup asks again when a slot is freed, so only the
/// settlement that ends a call may wake it.
#[tokio::test]
async fn a_failed_call_wakes_one_waiting_lookup_only_when_it_ends_a_reservation() {
    let f = Fixture::new().await;
    let (tenant, effect) = (f.scope.tenant_id, Uuid::new_v4());
    sqlx::query("INSERT INTO memory_provider_usage(id,tenant_id,binding_id,actor_id,surface,assignment_revision,assignment,state,purpose,requests_reserved,reserved_microusd,lineages,incarnations,expires_at) VALUES($1,$2,$3,$4,'memory.rerank',1,'{}','dispatched','recall',1,0,'{}','{}',clock_timestamp()+interval '1 minute')")
        .bind(effect).bind(tenant).bind(f.scope.binding_id).bind(f.scope.actor_id)
        .execute(&f.pool).await.unwrap();
    let mut woken = vec![];
    for id in [Uuid::new_v4(), effect, effect] {
        let until = tokio::time::Instant::now() + Duration::from_secs(600);
        let mut waits = std::pin::pin!(f.service.slot_freed(tenant, until));
        assert!(!ended(waits.as_mut()).await);
        f.service.settle_failed(tenant, id, None).await.unwrap();
        woken.push(ended(waits).await);
    }
    assert_eq!(
        woken,
        [false, true, false],
        "no row, a live row, an ended row"
    );
}
/// Whether this wait is over now.
async fn ended(waits: std::pin::Pin<&mut impl std::future::Future<Output = ()>>) -> bool {
    tokio::select! { biased; () = waits => true, () = std::future::ready(()) => false }
}
