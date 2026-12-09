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

    // Persistent saturation is still Busy after exactly four retries. It must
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
    assert_eq!(after - before, 5);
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
