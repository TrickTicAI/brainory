use super::*;
use crate::memory::{
    jobs::{
        self,
        registry::{Descriptor, Failure, Handler, PurposeClass, Step},
    },
    ports::Model as ModelPort,
};
use memory_protocol::memory::jobs::{Purpose, Reference, Submission, VERSION};
struct Invoke(Arc<dyn ModelPort>);
#[async_trait::async_trait]
impl Handler for Invoke {
    async fn execute(&self, ctx: &jobs::Context, _: &Value) -> std::result::Result<Step, Failure> {
        let result = ctx
            .model(
                self.0.as_ref(),
                "memory.embedding",
                &adapters::setup(Capability::Embedding),
            )
            .await?;
        Ok(Step { done: true, result })
    }
    async fn commit(
        &self,
        _: &mut sqlx::Transaction<'static, sqlx::Postgres>,
        _: &Reference,
        _: &Value,
    ) -> jobs::Result<()> {
        Ok(())
    }
}
#[tokio::test]
async fn durable_worker_port_carries_policy_and_rejects_forged_or_stale_permits() {
    let f = Fixture::new().await;
    f.policies(true).await;
    let rev = f.draft(f.assignment()).await;
    assert_eq!(f.test(rev).await["verified"], true);
    f.ok(
        "PATCH",
        "/settings/model-surfaces/memory.embedding/assignment",
        rev,
        json!({"action":"apply"}),
    )
    .await;
    let model = f
        .service
        .bind_model(&f.scope, &f.fence, Surface::Embedding)
        .await
        .unwrap();
    // A saved draft cannot invalidate the working active assignment handle.
    f.ok(
        "PATCH",
        "/settings/model-surfaces/memory.embedding/assignment",
        rev + 1,
        json!({"action":"draft","assignment":{"state":"deterministic"}}),
    )
    .await;
    let reference = Reference {
        scope: f.scope.clone(),
        fence: f.fence.clone(),
        egress_revision: 1,
        workspace_id: None,
        observation_id: None,
        sources: vec![],
        purpose: Purpose::Setup,
    };
    assert!(model
        .call(
            &Permit {
                reference: &reference,
                effect_id: Uuid::new_v4(),
                internal: true
            },
            "memory.embedding",
            &Value::Null
        )
        .await
        .is_err());
    let mut registry = jobs::registry::Registry::default();
    registry
        .register(
            Descriptor {
                kind: "memory.setup_verify",
                capability: "memory.manage_models",
                purpose: PurposeClass::Setup,
            },
            Arc::new(Invoke(model)),
        )
        .unwrap();
    let worker = jobs::Worker::new(f.pool.clone(), AuthoritySelection::OwnedFixture, registry);
    sqlx::query("INSERT INTO memory_job_egress(binding_id,model_allowed,cloud_allowed) VALUES($1,true,true)").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    let request = Submission {
        version: VERSION,
        kind: "memory.setup_verify".into(),
        reference,
        idempotency_key: Uuid::new_v4(),
        payload: Value::Null,
    };
    let job = worker.submit(request).await.unwrap();
    assert!(worker.run_one().await.unwrap());
    assert_eq!(
        worker
            .status(&f.scope, &f.fence, job.id)
            .await
            .unwrap()
            .state,
        "succeeded"
    );
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 2);
}
#[tokio::test]
async fn provider_erasure_scrubs_owned_cache_and_preserves_content_free_accounting() {
    let f = Fixture::new().await;
    // This fixture tests erasure, not provider setup latency under CI load.
    let mut setup_policy = policy();
    setup_policy.limits.timeout_ms = 10_000;
    for scope in ["tenant", "project"] {
        f.ok(
            "PUT",
            "/settings/memory-budget",
            0,
            json!({"scope":scope,"policy":setup_policy}),
        )
        .await;
    }
    let rev = f.draft(f.assignment()).await;
    let setup = f.test(rev).await;
    assert_eq!(
        setup["verified"], true,
        "provider setup state: {}",
        setup["state"]
    );
    let lineage = Uuid::new_v4();
    let incarnation = Uuid::new_v4();
    let ledger = Uuid::new_v4();
    sqlx::query("UPDATE memory_provider_usage SET lineages=ARRAY[$1],incarnations=ARRAY[$2]")
        .bind(lineage)
        .bind(incarnation)
        .execute(&f.pool)
        .await
        .unwrap();
    let cached: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_provider_usage WHERE response IS NOT NULL OR request_mac IS NOT NULL",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(cached, 1);
    assert_eq!(
        f.service.erase_batch(&f.scope, &f.fence, ledger).await,
        Err(Error::NotFound)
    );
    sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id,source_incarnation) VALUES($1,$2,$3,1,$4,$5)").bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(ledger).bind(lineage).bind(incarnation).execute(&f.pool).await.unwrap();
    assert!(f
        .service
        .verify_absent(&f.scope, &f.fence, ledger)
        .await
        .unwrap());
    assert!(f
        .service
        .erase_batch(&f.scope, &f.fence, ledger)
        .await
        .unwrap());
    assert!(f
        .service
        .verify_absent(&f.scope, &f.fence, ledger)
        .await
        .unwrap());
    let (count,dirty):(i64,i64)=sqlx::query_as("SELECT count(*),count(*) FILTER(WHERE response IS NOT NULL OR request_mac IS NOT NULL) FROM memory_provider_usage").fetch_one(&f.pool).await.unwrap();
    assert_eq!((count, dirty), (1, 0));
    let export = f
        .service
        .export_page(&f.scope, &f.fence, None)
        .await
        .unwrap();
    assert_eq!(export["usage"][0]["cost"]["source"], "observed");
    assert!(!export.to_string().contains("Synthetic memory"));
}
#[tokio::test]
async fn project_grant_cannot_raise_tenant_limits() {
    let f = Fixture::new().await;
    let request = f.request(
        "PUT",
        "/settings/memory-budget",
        0,
        json!({"scope":"tenant","policy":policy()}),
    );
    assert_eq!(f.service.dispatch(request).await.status, 403);
}

struct InvokeGeneration(Arc<dyn ModelPort>);
#[async_trait::async_trait]
impl Handler for InvokeGeneration {
    async fn execute(&self, ctx: &jobs::Context, _: &Value) -> std::result::Result<Step, Failure> {
        let input = crate::memory::providers::generation::synthetic(
            memory_protocol::memory::providers::generation::Mode::Usefulness,
        );
        let result = ctx
            .model(self.0.as_ref(), Surface::UsefulnessJudge.key(), &input)
            .await?;
        Ok(Step { done: true, result })
    }
    async fn commit(
        &self,
        _: &mut sqlx::Transaction<'static, sqlx::Postgres>,
        _: &Reference,
        _: &Value,
    ) -> jobs::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn dynamic_worker_checks_resolved_cloud_placement_before_reserving_budget() {
    let f = Fixture::new().await;
    f.policies(true).await;
    let Assignment::Model { mut selection } = f.assignment() else {
        unreachable!()
    };
    selection.capability = Capability::StructuredGeneration;
    selection.space = None;
    sqlx::query("INSERT INTO memory_provider_assignments(binding_id,surface,active_revision,active) VALUES($1,$2,1,$3)")
        .bind(f.scope.binding_id).bind(Surface::UsefulnessJudge.key()).bind(json!(Assignment::Model { selection })).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_job_egress(binding_id,model_allowed,cloud_allowed) VALUES($1,true,false)")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    let mut registry = jobs::registry::Registry::default();
    registry
        .register(
            Descriptor {
                kind: "memory.setup_verify",
                capability: "memory.manage_models",
                purpose: PurposeClass::Setup,
            },
            Arc::new(InvokeGeneration(
                f.service
                    .worker_generation(Surface::UsefulnessJudge)
                    .unwrap(),
            )),
        )
        .unwrap();
    let worker = jobs::Worker::new(f.pool.clone(), AuthoritySelection::OwnedFixture, registry);
    let mut request = Submission {
        version: VERSION,
        kind: "memory.setup_verify".into(),
        idempotency_key: Uuid::new_v4(),
        payload: Value::Null,
        reference: Reference {
            scope: f.scope.clone(),
            fence: f.fence.clone(),
            egress_revision: 1,
            workspace_id: None,
            observation_id: None,
            sources: vec![],
            purpose: Purpose::Setup,
        },
    };
    let denied = worker.submit(request.clone()).await.unwrap();
    assert!(worker.run_one().await.unwrap());
    assert_ne!(
        worker
            .status(&f.scope, &f.fence, denied.id)
            .await
            .unwrap()
            .state,
        "succeeded"
    );
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 0);
    let reserved: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_provider_usage WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(reserved, 0);
    // The same composition works once the fixture permits its resolved cloud placement.
    request.reference.egress_revision = sqlx::query_scalar(
        "UPDATE memory_job_egress SET cloud_allowed=true WHERE binding_id=$1 RETURNING revision",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    request.idempotency_key = Uuid::new_v4();
    let allowed = worker.submit(request).await.unwrap();
    assert!(worker.run_one().await.unwrap());
    let receipt = worker.status(&f.scope, &f.fence, allowed.id).await.unwrap();
    assert_eq!(
        receipt.state,
        "succeeded",
        "{receipt:?}; calls={}",
        f.fake.calls.load(Ordering::SeqCst)
    );
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn concurrency_refused_job_retries_same_effect_without_exhausting_attempts() {
    let f = Fixture::new().await;
    f.policies(true).await;
    let rev = f.draft(f.assignment()).await;
    assert_eq!(f.test(rev).await["verified"], true);
    f.ok(
        "PATCH",
        "/settings/model-surfaces/memory.embedding/assignment",
        rev,
        json!({"action":"apply"}),
    )
    .await;
    let model = f
        .service
        .bind_model(&f.scope, &f.fence, Surface::Embedding)
        .await
        .unwrap();
    let mut registry = jobs::registry::Registry::default();
    registry
        .register(
            Descriptor {
                kind: "memory.setup_verify",
                capability: "memory.manage_models",
                purpose: PurposeClass::Setup,
            },
            Arc::new(Invoke(model)),
        )
        .unwrap();
    let worker = jobs::Worker::new(f.pool.clone(), AuthoritySelection::OwnedFixture, registry);
    sqlx::query("INSERT INTO memory_job_egress(binding_id,model_allowed,cloud_allowed) VALUES($1,true,true)")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    let job = worker
        .submit(Submission {
            version: VERSION,
            kind: "memory.setup_verify".into(),
            reference: Reference {
                scope: f.scope.clone(),
                fence: f.fence.clone(),
                egress_revision: 1,
                workspace_id: None,
                observation_id: None,
                sources: vec![],
                purpose: Purpose::Setup,
            },
            idempotency_key: Uuid::new_v4(),
            payload: Value::Null,
        })
        .await
        .unwrap();
    let mut p = policy();
    p.limits.concurrency = 0;
    f.ok(
        "PUT",
        "/settings/memory-budget",
        1,
        json!({"scope":"tenant","policy":p}),
    )
    .await;
    for _ in 0..6 {
        assert!(worker.run_one().await.unwrap());
        let state = worker.status(&f.scope, &f.fence, job.id).await.unwrap();
        assert_eq!(state.state, "queued");
        assert_eq!(state.reason.as_deref(), Some("concurrency"));
        let (attempts, delayed): (i32, bool) = sqlx::query_as(
            "SELECT attempts,available_at>clock_timestamp() FROM memory_jobs WHERE id=$1",
        )
        .bind(job.id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        assert_eq!(attempts, 0);
        assert!(delayed);
        sqlx::query("UPDATE memory_jobs SET available_at=clock_timestamp() WHERE id=$1")
            .bind(job.id)
            .execute(&f.pool)
            .await
            .unwrap();
    }
    let effect: Uuid =
        sqlx::query_scalar("SELECT effect_id FROM memory_job_effects WHERE job_id=$1")
            .bind(job.id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 1); // setup only
    p.limits.concurrency = 32;
    f.ok(
        "PUT",
        "/settings/memory-budget",
        2,
        json!({"scope":"tenant","policy":p}),
    )
    .await;
    assert!(worker.run_one().await.unwrap());
    assert_eq!(
        worker
            .status(&f.scope, &f.fence, job.id)
            .await
            .unwrap()
            .state,
        "succeeded"
    );
    let dispatched: Uuid =
        sqlx::query_scalar("SELECT id FROM memory_provider_usage WHERE job_id=$1")
            .bind(job.id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(dispatched, effect);
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 2);
}
