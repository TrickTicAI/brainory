use super::*;
use crate::memory::jobs::{
    registry::{Failure, Registry},
    Worker,
};
use crate::memory::ports::Permit;
use memory_protocol::memory::providers::generation::{Mode as GenerationMode, Request};
use std::sync::atomic::{AtomicUsize, Ordering};
struct Judge {
    audit: bool,
    calls: AtomicUsize,
    approve: bool,
}
#[async_trait::async_trait]
impl Model for Judge {
    fn cloud(&self) -> bool {
        false
    }
    async fn call(
        &self,
        p: &Permit<'_>,
        _: &str,
        input: &Value,
    ) -> std::result::Result<Value, Failure> {
        assert!(p.internal);
        self.calls.fetch_add(1, Ordering::SeqCst);
        let request: Request = serde_json::from_value(input.clone()).unwrap();
        assert_eq!(self.audit, request.mode == GenerationMode::PromotionAudit);
        assert!(request.evidence.get("primary_vote").is_none());
        let results=request.evidence["candidates"].as_array().unwrap().iter().map(|c|{
            let mut v=json!({"id":c["id"],"score":if self.approve{0.9}else{0.2},"reason":"Synthetic independent evidence"});
            if self.audit {v["approved"]=json!(self.approve)}
            v
        }).collect::<Vec<_>>();
        Ok(
            json!({"origin":"model","judged":true,"model":{"provider":"synthetic","model":if self.audit {"independent"} else {"producer"},"revision":"1"},"producer":{"provider":"synthetic","model":"writer","revision":"1"},"output":{"results":results}}),
        )
    }
}
#[tokio::test]
async fn scheduled_second_opinion_is_independent_terminal_and_audited() {
    if skip() {
        return;
    }
    for agree in [true, false] {
        let f = Fixture::new().await;
        *f.fake.quality.lock().unwrap() =
            json!({"score":0.4,"reason":"Requires a second opinion."});
        f.submit(Options::default()).await;
        f.drain().await;
        // EX-14 decides an unsure vote at once. Rebuild the state a candidate
        // left before it, pending its second opinion, which the backlog holds.
        sqlx::query(
            "UPDATE memory_write_candidates SET status='pending',result_id=NULL,revision=1,created_at=clock_timestamp()-interval '25 hours'",
        )
        .execute(&f.pool)
        .await
        .unwrap();
        let primary = Arc::new(Judge {
            audit: false,
            calls: AtomicUsize::new(0),
            approve: true,
        });
        let audit = Arc::new(Judge {
            audit: true,
            calls: AtomicUsize::new(0),
            approve: agree,
        });
        let mut registry = Registry::default();
        jobs::processing::register(&mut registry);
        jobs::learning::register(
            &mut registry,
            f.store.clone(),
            primary.clone(),
            audit.clone(),
        )
        .unwrap();
        let worker = Worker::new(
            f.pool.clone(),
            crate::memory::store::items::AuthoritySelection::OwnedFixture,
            registry,
        );
        assert_eq!(worker.dispatch_learning().await.unwrap(), 1);
        assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
        assert!(worker.run_one().await.unwrap());
        assert!(worker.run_one().await.unwrap());
        assert_eq!(primary.calls.load(Ordering::SeqCst), 1);
        assert_eq!(audit.calls.load(Ordering::SeqCst), 1);
        let (status, owner): (String, bool) =
            sqlx::query_as("SELECT status,owner_action_required FROM memory_write_candidates")
                .fetch_one(&f.pool)
                .await
                .unwrap();
        if agree {
            assert_eq!(status, "promoted");
            assert!(!owner);
            crate::memory::quality::Quality::new(f.store.clone())
                .configure(&f.scope, &f.fence, true, 86400)
                .await
                .unwrap();
            assert_eq!(worker.dispatch_learning().await.unwrap(), 1);
            assert!(worker.run_one().await.unwrap());
            let report: Value = sqlx::query_scalar("SELECT report FROM memory_promotion_audits")
                .fetch_one(&f.pool)
                .await
                .unwrap();
            assert_eq!(report["independent"], true);
            assert_eq!(report["sample_size"], 1);
            assert_eq!(audit.calls.load(Ordering::SeqCst), 2);
            let (primary, audit_identity): (Value, Value) = sqlx::query_as(
                "SELECT primary_identity,audit_identity FROM memory_candidate_judgments",
            )
            .fetch_one(&f.pool)
            .await
            .unwrap();
            assert_eq!(
                primary,
                json!({"provider":"synthetic","model":"producer","revision":"1"})
            );
            assert_eq!(
                audit_identity,
                json!({"provider":"synthetic","model":"independent","revision":"1"})
            );
            let identity: Value =
                sqlx::query_scalar("SELECT model_identity FROM memory_promotion_audits")
                    .fetch_one(&f.pool)
                    .await
                    .unwrap();
            assert_eq!(identity, audit_identity);
            // Upgrade from the current persisted shape: existing judgments,
            // assignments and immutable item history survive initialization.
            // Before EX-41 these identities contained only model and revision.
            sqlx::query("UPDATE memory_candidate_judgments SET primary_identity=primary_identity-'provider',audit_identity=audit_identity-'provider' WHERE binding_id=$1")
                .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
            sqlx::query("UPDATE memory_promotion_audits SET model_identity=model_identity-'provider',producer_identity=producer_identity-'provider' WHERE binding_id=$1")
                .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
            sqlx::query("INSERT INTO memory_provider_history(binding_id,surface,revision,active) SELECT binding_id,surface,active_revision,active FROM memory_provider_assignments WHERE binding_id=$1")
                .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
            let tables = [
                "memory_candidate_judgments",
                "memory_promotion_audits",
                "memory_provider_assignments",
                "memory_provider_history",
                "memory_item_versions",
            ];
            let mut before = Vec::new();
            for table in tables {
                let rows: Vec<Value> = sqlx::query_scalar(&format!("SELECT to_jsonb(t) FROM {table} t WHERE binding_id=$1 ORDER BY to_jsonb(t)::text"))
                    .bind(f.scope.binding_id).fetch_all(&f.pool).await.unwrap();
                assert!(!rows.is_empty());
                before.push(rows);
            }
            // Restore the exact previous reason constraint, then apply the
            // upgrade SQL against populated current-shape tables.
            sqlx::raw_sql("ALTER TABLE memory_jobs DROP CONSTRAINT memory_jobs_reason_check; ALTER TABLE memory_jobs ADD CONSTRAINT memory_jobs_reason_check CHECK(reason IN ('unavailable','version','retry_exhausted','permanent','policy','cancelled','timeout','transient','invalid_output','refused','outcome_unknown','quota','credentials'));")
                .execute(&f.pool).await.unwrap();
            sqlx::raw_sql(include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../migrations/20261020004100_memory_judge_independence.sql"
            )))
            .execute(&f.pool)
            .await
            .unwrap();
            crate::db::run_migrations(&f.pool).await.unwrap();
            let mut registry = Registry::default();
            jobs::processing::register(&mut registry);
            jobs::learning::register(
                &mut registry,
                f.store.clone(),
                Arc::new(Judge {
                    audit: false,
                    calls: AtomicUsize::new(0),
                    approve: true,
                }),
                audit.clone(),
            )
            .unwrap();
            for (table, expected) in tables.into_iter().zip(before) {
                let rows: Vec<Value> = sqlx::query_scalar(&format!("SELECT to_jsonb(t) FROM {table} t WHERE binding_id=$1 ORDER BY to_jsonb(t)::text"))
                    .bind(f.scope.binding_id).fetch_all(&f.pool).await.unwrap();
                assert_eq!(rows, expected, "upgrade changed {table}");
            }
        } else {
            // EX-14: a disagreement is rejected, never left for the owner.
            assert_eq!(status, "rejected");
            assert!(!owner);
        }
        assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
        assert_eq!(primary.calls.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn a_midband_memory_that_fails_the_daily_audit_is_archived() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    *f.fake.quality.lock().unwrap() = json!({"score":0.6,"reason":"In between."});
    f.submit(Options::default()).await;
    f.drain().await;
    let item: String = sqlx::query_scalar("SELECT result_id FROM memory_write_candidates")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    let audit = Arc::new(Judge {
        audit: true,
        calls: AtomicUsize::new(0),
        approve: false,
    });
    let mut registry = Registry::default();
    jobs::processing::register(&mut registry);
    jobs::learning::register(
        &mut registry,
        f.store.clone(),
        Arc::new(Judge {
            audit: false,
            calls: AtomicUsize::new(0),
            approve: true,
        }),
        audit.clone(),
    )
    .unwrap();
    let worker = Worker::new(
        f.pool.clone(),
        crate::memory::store::items::AuthoritySelection::OwnedFixture,
        registry,
    );
    crate::memory::quality::Quality::new(f.store.clone())
        .configure(&f.scope, &f.fence, true, 86400)
        .await
        .unwrap();
    assert_eq!(worker.dispatch_learning().await.unwrap(), 1);
    assert!(worker.run_one().await.unwrap());
    assert_eq!(audit.calls.load(Ordering::SeqCst), 1);
    // A single rejection still archives the item, but is not a precision rate.
    assert!(!sqlx::query_scalar::<_, bool>(
        "SELECT active FROM memory_quality_alarms WHERE code='promotion_audit_low_precision'"
    )
    .fetch_one(&f.pool)
    .await
    .unwrap());
    assert!(!sqlx::query_scalar::<_, bool>(
        "SELECT active FROM memory_quality_alarms WHERE code='promotion_audit_unavailable'"
    )
    .fetch_one(&f.pool)
    .await
    .unwrap());
    // The worker archives it once the audit job is done.
    assert_eq!(worker.dispatch_learning().await.unwrap(), 1);
    assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
    let report: Value = sqlx::query_scalar("SELECT report FROM memory_promotion_audits")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(report["failed_midband"], json!([item]));
    assert_eq!(report["archived_midband"], json!([item]));
    let (status, reason): (String, String) = sqlx::query_as("SELECT status,payload#>>'{metadata,automatic_decision,archived,reason}' FROM memory_item_versions WHERE predecessor_id=$1 AND is_latest")
        .bind(&item).fetch_one(&f.pool).await.unwrap();
    assert_eq!(
        (status.as_str(), reason.as_str()),
        ("archived", "promotion_audit_failed")
    );
}

#[tokio::test]
async fn empty_daily_audits_record_reasons_and_do_not_starve_later_bindings() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let mut registry = Registry::default();
    jobs::processing::register(&mut registry);
    jobs::learning::register(
        &mut registry,
        f.store.clone(),
        Arc::new(Judge {
            audit: false,
            calls: AtomicUsize::new(0),
            approve: true,
        }),
        Arc::new(Judge {
            audit: true,
            calls: AtomicUsize::new(0),
            approve: true,
        }),
    )
    .unwrap();
    let worker = Worker::new(
        f.pool.clone(),
        crate::memory::store::items::AuthoritySelection::OwnedFixture,
        registry,
    );
    for n in 0..6 {
        let mut scope = f.scope.clone();
        if n > 0 {
            scope.binding_id = Uuid::new_v4();
            scope.upstream_project_id = format!("empty-{n}");
            scope.repository_id = Some(Uuid::new_v4());
            sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,'project',$4)").bind(scope.binding_id).bind(scope.tenant_id).bind(scope.repository_id).bind(&scope.upstream_project_id).execute(&f.pool).await.unwrap();
            sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$4,$5,$6,false,now()+interval '1 day')").bind(Uuid::new_v4()).bind(scope.binding_id).bind(scope.actor_id).bind(Uuid::new_v4()).bind(&scope.capabilities).bind(&scope.sensitivities).execute(&f.pool).await.unwrap();
            sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode) VALUES($1,true,$2,$3,true,'learn')").bind(scope.binding_id).bind(&f.fence.policy_epochs).bind(f.fence.permission_revision).execute(&f.pool).await.unwrap();
            sqlx::query("INSERT INTO memory_job_egress(binding_id,model_allowed) VALUES($1,true)")
                .bind(scope.binding_id)
                .execute(&f.pool)
                .await
                .unwrap();
        }
        crate::memory::quality::Quality::new(f.store.clone())
            .configure(&scope, &f.fence, true, 86400)
            .await
            .unwrap();
    }
    assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM memory_quality_runs WHERE kind='promotion_audit'"
        )
        .fetch_one(&f.pool)
        .await
        .unwrap(),
        4
    );
    assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
    let reports: Vec<(String, Value)> =
        sqlx::query_as("SELECT state,report FROM memory_quality_runs WHERE kind='promotion_audit'")
            .fetch_all(&f.pool)
            .await
            .unwrap();
    assert_eq!(reports.len(), 6);
    for (state, report) in reports {
        assert_eq!(state, "insufficient_data");
        assert!(report["reason"].as_str().unwrap().contains("No eligible"));
    }
    assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
    assert_eq!(f.count("memory_jobs").await, 0);
}

#[tokio::test]
async fn background_daily_audit_waits_through_limit_and_catches_up() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    // Dispatch needs one eligible promotion, independent of consolidation retries.
    let mut promoted = f.record.clone();
    promoted.pinned = false;
    promoted.read_only = false;
    promoted.trust_tier = "derived_trusted".into();
    promoted.source_authority = "agent".into();
    promoted.created_by_actor_type = "agent".into();
    f.add(promoted).await;
    sqlx::query("INSERT INTO memory_provider_assignments(binding_id,surface,active_revision,active) SELECT binding_id,$1,1,active FROM memory_provider_assignments WHERE surface='memory.distill_quality_judge'")
        .bind(memory_protocol::memory::providers::Surface::PromotionAuditJudge.key())
        .execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_background_accounts(tenant_id,provider,credential_revision,adapters,paused_until,reset_known) VALUES($1,'fixture',0,ARRAY['fixture'],'infinity',true)")
        .bind(f.scope.tenant_id).execute(&f.pool).await.unwrap();
    let audit = Arc::new(Judge {
        audit: true,
        calls: AtomicUsize::new(0),
        approve: true,
    });
    let mut registry = Registry::default();
    jobs::processing::register(&mut registry);
    jobs::learning::register(
        &mut registry,
        f.store.clone(),
        Arc::new(Judge {
            audit: false,
            calls: AtomicUsize::new(0),
            approve: true,
        }),
        audit.clone(),
    )
    .unwrap();
    let worker = Worker::new(
        f.pool.clone(),
        crate::memory::store::items::AuthoritySelection::OwnedFixture,
        registry,
    );
    crate::memory::quality::Quality::new(f.store.clone())
        .configure(&f.scope, &f.fence, true, 86400)
        .await
        .unwrap();
    assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
    let runs: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_quality_runs WHERE kind='promotion_audit'")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(runs, 0, "the pause must not consume today's audit");
    assert_eq!(audit.calls.load(Ordering::SeqCst), 0);
    // Another background surface has successfully probed this same account.
    sqlx::query(
        "UPDATE memory_background_accounts SET paused_until=NULL,last_success_at=clock_timestamp()",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    assert_eq!(worker.dispatch_learning().await.unwrap(), 1);
    assert!(worker.run_one().await.unwrap());
    assert_eq!(audit.calls.load(Ordering::SeqCst), 1);
    assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
}
