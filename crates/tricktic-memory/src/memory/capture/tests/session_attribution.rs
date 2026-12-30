use super::*;
use crate::memory::domain::{self, Applicability, Source, Version};
use crate::memory::store::items::fixture::FixturePage;

async fn global(f: &Fixture) -> (Scope, domain::Record) {
    let mut s = f.scope.clone();
    s.binding_id = Uuid::new_v4();
    s.scope_type = "global_user".into();
    s.upstream_project_id = s.upstream_owner_id.clone();
    s.repository_id = None;
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,scope_type,upstream_project_id) VALUES($1,$2,'global_user',$3)")
        .bind(s.binding_id).bind(s.tenant_id).bind(&s.upstream_project_id).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$4,$5,$6,false,now()+interval '1 hour')")
        .bind(Uuid::new_v4()).bind(s.binding_id).bind(s.actor_id).bind(Uuid::new_v4()).bind(&s.capabilities).bind(&s.sensitivities).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode) VALUES($1,true,ARRAY[1,1,1],1,true,'learn')")
        .bind(s.binding_id).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_job_egress(binding_id,model_allowed) VALUES($1,true)")
        .bind(s.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    let mut record = domain::tests::record();
    record.id = format!("mem_{}", Uuid::new_v4());
    record.aliases.clear();
    record.lineage_id = Uuid::new_v4();
    record.scope_type = s.scope_type.clone();
    record.scope_id = s.upstream_project_id.clone();
    record.applicability = Applicability::OwnerPreference;
    record.title = "Synthetic global preference".into();
    record.content = "Synthetic durable global preference.".into();
    let source = Source {
        id: format!("memsrc_{}", Uuid::new_v4()),
        incarnation_id: Uuid::new_v4(),
        source_type: "run".into(),
        source_id: "fixture-run".into(),
        trust_tier: "owner".into(),
        source_authority: "owner".into(),
        excerpt_ref: None,
        evidence_note: None,
        metadata: json!({}),
        created_at: record.created_at.clone(),
        extensions: Default::default(),
    };
    f.capture
        .store
        .import_fixture(
            &s,
            &f.fence,
            FixturePage {
                schema: domain::FIXTURE_SCHEMA.into(),
                source_revision: domain::SOURCE_REVISION.into(),
                snapshot_revision: 1,
                deletion_watermark: 0,
                items: vec![Version {
                    record: record.clone(),
                    sources: vec![source],
                    recorded_until: None,
                    successor_id: None,
                }],
                erased: vec![],
                next_after: None,
            },
        )
        .await
        .unwrap();
    (s, record)
}
async fn session(f: &Fixture) -> Uuid {
    sqlx::query_scalar("SELECT session_id FROM memory_capture_sources WHERE id=$1")
        .bind(f.source)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}
async fn lookup(f: &Fixture, s: &Scope, session: Uuid) -> Value {
    let value = Retrieval {
        store: f.capture.store.clone(),
        provider: None,
    }
    .recall(
        s,
        &f.fence,
        Recall {
            query: "synthetic".into(),
            session_id: Some(session),
            ..Default::default()
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(value["items"].as_array().unwrap().len(), 1);
    value
}

#[tokio::test]
async fn global_project_and_mixed_sessions_grade_on_item_binding_and_count_once() {
    for (project_lookup, global_lookup) in [(false, true), (true, false), (true, true)] {
        let f = fixture().await;
        import_memory(&f).await;
        let (g, record) = global(&f).await;
        let session = session(&f).await;
        if project_lookup {
            recall(&f).await;
        }
        if global_lookup {
            lookup(&f, &g, session).await;
            lookup(&f, &g, session).await;
        }
        final_handoff(&f).await;
        let expected = i64::from(project_lookup) + i64::from(global_lookup);
        assert_eq!(queue_count(&f).await, expected);
        let fake = UsefulnessJudge::new(0);
        let worker = worker(&f, fake.clone()).await;
        assert_eq!(worker.dispatch_learning().await.unwrap(), expected as usize);
        for _ in 0..expected {
            assert!(worker.run_one().await.unwrap());
        }
        assert_eq!(fake.calls.load(Ordering::SeqCst), expected as usize);
        assert_eq!(worker.dispatch_learning().await.unwrap(), 0);
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM memory_feedback_eligible WHERE source='judged.v1' AND binding_id=$1 AND item_id=$2").bind(g.binding_id).bind(&record.id).fetch_one(&f.pool).await.unwrap();
        assert_eq!(count, i64::from(global_lookup));
        let q = Quality::new(f.capture.store.clone());
        let project = q.scorecard(&f.scope, &f.fence, 1).await.unwrap();
        let global = q.scorecard(&g, &f.fence, 1).await.unwrap();
        assert_eq!(project["today"]["inputs"]["sessions"], 1);
        assert_eq!(global["today"]["inputs"]["sessions"], 0);
        assert_eq!(
            project["today"]["inputs"]["live_quality"]["daily"]["sessions_with_nonempty_recall"],
            1
        );
        assert_eq!(
            project["today"]["inputs"]["live_quality"]["daily"]["deliberate_use"]
                ["sessions_with_deliberate_use"],
            1
        );
        let report = crate::memory::quality::report::aggregate(&[
            q.report(&f.scope, &f.fence).await.unwrap(),
            q.report(&g, &f.fence).await.unwrap(),
        ]);
        assert_eq!(report["session_counts"]["total"], 1);
        assert_eq!(report["session_counts"]["without_capture"], 0);
        sqlx::query("UPDATE memory_capture_sources SET excluded=true WHERE id=$1")
            .bind(f.source)
            .execute(&f.pool)
            .await
            .unwrap();
        let eligible: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_feedback_eligible")
            .fetch_one(&f.pool)
            .await
            .unwrap();
        assert_eq!(eligible, 0);
    }
}

#[tokio::test]
async fn missing_capture_sessions_have_separate_explained_counts_and_actor_identity() {
    let f = fixture().await;
    import_memory(&f).await;
    let (g, _) = global(&f).await;
    // One recorded session, one global-only orphan, and one project/global orphan.
    lookup(&f, &g, session(&f).await).await;
    let outside = Uuid::new_v4();
    lookup(&f, &g, outside).await;
    let orphan = Uuid::new_v4();
    lookup(&f, &f.scope, orphan).await;
    lookup(&f, &g, orphan).await;
    // Another actor reusing the same opaque UUID is a separate session.
    let receipt = lookup(&f, &g, Uuid::new_v4()).await;
    sqlx::query("UPDATE memory_retrieval_receipts SET actor_id=$2,session_id=$3 WHERE id=$1")
        .bind(
            receipt["recall_id"]
                .as_str()
                .unwrap()
                .parse::<Uuid>()
                .unwrap(),
        )
        .bind(Uuid::new_v4())
        .bind(outside)
        .execute(&f.pool)
        .await
        .unwrap();
    let q = Quality::new(f.capture.store.clone());
    let p = q.report(&f.scope, &f.fence).await.unwrap();
    let g = q.report(&g, &f.fence).await.unwrap();
    assert_eq!(p["session_counts"]["total"], 2);
    assert_eq!(p["session_counts"]["without_capture"], 1);
    assert_eq!(g["session_counts"]["total"], 2);
    assert_eq!(g["session_counts"]["without_capture"], 2);
    let report = crate::memory::quality::report::aggregate(&[p, g]);
    assert_eq!(report["session_counts"]["total"], 4);
    assert_eq!(report["session_counts"]["without_capture"], 3);
    assert!(report["session_counts"]["explanation"]
        .as_str()
        .unwrap()
        .contains("cannot be graded"));
}

#[tokio::test]
async fn global_grading_rechecks_grant_policy_egress_and_source_exclusion() {
    for fence in ["grant", "policy", "egress", "excluded", "actor"] {
        let f = fixture().await;
        let (g, _) = global(&f).await;
        let receipt = lookup(&f, &g, session(&f).await).await;
        final_handoff(&f).await;
        let fake = UsefulnessJudge::new(0);
        let worker = worker(&f, fake.clone()).await;
        assert_eq!(worker.dispatch_learning().await.unwrap(), 1);
        match fence {
            "grant" => {
                sqlx::query("UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE binding_id=$1").bind(g.binding_id).execute(&f.pool).await.unwrap();
            }
            "policy" => {
                sqlx::query("UPDATE memory_item_store_state SET mode='read_only',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1").bind(g.binding_id).execute(&f.pool).await.unwrap();
            }
            "egress" => {
                sqlx::query("UPDATE memory_job_egress SET model_allowed=false,revision=revision+1 WHERE binding_id=$1").bind(g.binding_id).execute(&f.pool).await.unwrap();
            }
            "excluded" => {
                sqlx::query("UPDATE memory_capture_sources SET excluded=true WHERE id=$1")
                    .bind(f.source)
                    .execute(&f.pool)
                    .await
                    .unwrap();
            }
            _ => {
                sqlx::query("UPDATE memory_retrieval_receipts SET actor_id=$2 WHERE id=$1")
                    .bind(
                        receipt["recall_id"]
                            .as_str()
                            .unwrap()
                            .parse::<Uuid>()
                            .unwrap(),
                    )
                    .bind(Uuid::new_v4())
                    .execute(&f.pool)
                    .await
                    .unwrap();
            }
        }
        // A policy trigger or claim-time source check may cancel before claim.
        worker.run_one().await.unwrap();
        let runnable: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_jobs WHERE kind='memory.usefulness_judge' AND state IN ('queued','running')")
            .fetch_one(&f.pool).await.unwrap();
        assert_eq!(runnable, 0, "{fence}");
        assert_eq!(fake.calls.load(Ordering::SeqCst), 0, "{fence}");
        let n: i64 =
            sqlx::query_scalar("SELECT count(*) FROM memory_feedback WHERE source='judged.v1'")
                .fetch_one(&f.pool)
                .await
                .unwrap();
        assert_eq!(n, 0);
    }
}

#[tokio::test]
async fn global_item_erasure_scrubs_project_judge_payload_and_votes() {
    let f = fixture().await;
    let (g, record) = global(&f).await;
    lookup(&f, &g, session(&f).await).await;
    final_handoff(&f).await;
    let worker = worker(&f, UsefulnessJudge::new(0)).await;
    worker.dispatch_learning().await.unwrap();
    worker.run_one().await.unwrap();
    sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id) VALUES($1,$2,$3,1,$4)")
        .bind(g.tenant_id).bind(g.binding_id).bind(Uuid::new_v4()).bind(record.lineage_id).execute(&f.pool).await.unwrap();
    let n:i64=sqlx::query_scalar("SELECT count(*) FROM memory_jobs WHERE kind='memory.usefulness_judge' AND (payload IS NOT NULL OR reference IS NOT NULL OR request_mac IS NOT NULL)").fetch_one(&f.pool).await.unwrap();
    assert_eq!(n, 0);
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_feedback")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn mixed_lookup_cap_and_repeat_final_span_share_one_session_allowance() {
    let f = fixture().await;
    let records = import_memories(&f, 205).await;
    let r = recall(&f).await;
    sqlx::query("UPDATE memory_retrieval_receipts SET selection=$2 WHERE id=$1")
        .bind(r["recall_id"].as_str().unwrap().parse::<Uuid>().unwrap())
        .bind(json!(records
            .iter()
            .map(|r| json!({"id":r.id,"revision":r.revision}))
            .collect::<Vec<_>>()))
        .execute(&f.pool)
        .await
        .unwrap();
    let (g, record) = global(&f).await;
    lookup(&f, &g, session(&f).await).await;
    let mut h = f.handoff().await;
    h.phase = "final".into();
    f.capture
        .handoff(&f.scope, &f.fence, h.clone())
        .await
        .unwrap();
    assert_eq!(queue_count(&f).await, 200);
    let n: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_feedback_judge_queue WHERE item_id=$1")
            .bind(record.id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(n, 1);
    let b = f.boundary(40, false).await.unwrap();
    h.admission_id = b.admission_id.unwrap();
    h.start = b.start;
    h.end = b.end;
    f.capture.handoff(&f.scope, &f.fence, h).await.unwrap();
    assert_eq!(queue_count(&f).await, 200);
}

use crate::memory::providers::{
    credentials::Custody,
    registry::{adapters, Providers},
};
use memory_protocol::memory::providers::{
    generation::{Mode as GenerationMode, Retention},
    Capability, Cost, Model, Placement,
};
struct Adapter {
    calls: AtomicUsize,
}
fn model() -> Model {
    Model {
        provider: "session-fixture".into(),
        model: "session-judge".into(),
        model_revision: "1".into(),
        catalog_revision: "1".into(),
        parameters: Default::default(),
        capability: Capability::StructuredGeneration,
        placement: Placement::Cloud,
        endpoint: "https://fixture.invalid/generate".into(),
        region: "fixture".into(),
        credential: None,
        space: None,
    }
}
#[async_trait::async_trait]
impl adapters::Adapter for Adapter {
    fn catalog(&self) -> Vec<adapters::CatalogEntry> {
        let m = model();
        vec![adapters::CatalogEntry {
            model: m.model,
            revision: m.model_revision,
            catalog_revision: m.catalog_revision,
            capability: m.capability,
            endpoints: vec![adapters::Endpoint {
                url: m.endpoint,
                region: m.region,
                placement: m.placement,
            }],
            allowed_parameters: vec![],
        }]
    }
    fn generation_modes(&self, _: &Model) -> Vec<GenerationMode> {
        vec![GenerationMode::Usefulness]
    }
    fn generation_retention(&self, _: &Model) -> Option<Retention> {
        Some(Retention::CollectionDenied)
    }
    fn synthetic_probe(&self, _: &Model) -> Value {
        crate::memory::providers::generation::synthetic(GenerationMode::Usefulness)
    }
    fn sends(&self, _: &Model, _: &Value) -> bool {
        true
    }
    async fn call(
        &self,
        _: &crate::memory::ports::Permit<'_>,
        m: &Model,
        _: Option<&crate::memory::providers::credentials::Material>,
        _: &Value,
    ) -> std::result::Result<adapters::Reply, adapters::Failure> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(adapters::Reply {
            value: json!({"output":{"verdict":"positive","score":0.8,"reason":"Synthetic observed outcome."}}),
            observed_model: m.model.clone(),
            billed_tokens: None,
            observed_revision: m.model_revision.clone(),
            cost: Cost::Unknown,
        })
    }
}
#[tokio::test]
async fn production_composition_grades_global_and_enforces_both_provider_policies() {
    for restriction in [
        "none",
        "global_cloud",
        "global_policy",
        "global_quota",
        "global_writer",
    ] {
        let mut f = fixture().await;
        let (g, record) = global(&f).await;
        lookup(&f, &g, session(&f).await).await;
        final_handoff(&f).await;
        let adapter = Arc::new(Adapter {
            calls: AtomicUsize::new(0),
        });
        let providers = Providers::new(
            f.pool.clone(),
            AuthoritySelection::OwnedFixture,
            Arc::new(Custody::fixture()),
            std::collections::BTreeMap::from([(
                "session-fixture".into(),
                adapter.clone() as Arc<dyn adapters::Adapter>,
            )]),
        );
        let assignment = json!({"state":"model","selection":model()});
        sqlx::query("INSERT INTO memory_provider_assignments(binding_id,surface,active_revision,active,active_health,active_checked_at) VALUES($1,'memory.usefulness_judge',1,$2,'ready',clock_timestamp())")
            .bind(f.scope.binding_id).bind(&assignment).execute(&f.pool).await.unwrap();
        let policy = json!({"cloud_allowed":true,"endpoints":[model().endpoint],"regions":["fixture"],"sensitivities":["normal","internal"],"diagnostic_body_capture":false,"limits":{"requests_per_hour":1000,"concurrency":4,"spend_microusd_per_hour":0,"max_attempts":1,"timeout_ms":120000}});
        for binding in [f.scope.tenant_id, f.scope.binding_id, g.binding_id] {
            let mut policy = policy.clone();
            if binding == g.binding_id {
                if restriction == "global_policy" {
                    policy["cloud_allowed"] = json!(false);
                }
                if restriction == "global_quota" {
                    policy["limits"]["requests_per_hour"] = json!(0);
                }
            }
            sqlx::query(
                "INSERT INTO memory_provider_policies(tenant_id,scope_id,policy) VALUES($1,$2,$3)",
            )
            .bind(f.scope.tenant_id)
            .bind(binding)
            .bind(policy)
            .execute(&f.pool)
            .await
            .unwrap();
        }
        sqlx::query("INSERT INTO memory_job_egress(binding_id,model_allowed,cloud_allowed) VALUES($1,true,true)").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
        if restriction != "global_cloud" {
            sqlx::query("UPDATE memory_job_egress SET cloud_allowed=true WHERE binding_id=$1")
                .bind(g.binding_id)
                .execute(&f.pool)
                .await
                .unwrap();
        }
        if restriction == "global_writer" {
            sqlx::query("INSERT INTO memory_provider_assignments(binding_id,surface,active_revision,active) VALUES($1,'memory.distill',1,$2)").bind(g.binding_id).bind(assignment).execute(&f.pool).await.unwrap();
        }
        let (registry, _) = crate::memory::jobs::startup::learning_registry(
            f.pool.clone(),
            AuthoritySelection::OwnedFixture,
            providers,
        )
        .unwrap();
        let worker = Worker::new(f.pool.clone(), AuthoritySelection::OwnedFixture, registry);
        assert_eq!(worker.dispatch_learning().await.unwrap(), 1);
        assert!(worker.run_one().await.unwrap());
        assert_eq!(
            adapter.calls.load(Ordering::SeqCst),
            usize::from(restriction == "none"),
            "{restriction}"
        );
        let n:i64=sqlx::query_scalar("SELECT count(*) FROM memory_feedback_eligible WHERE source='judged.v1' AND binding_id=$1").bind(g.binding_id).fetch_one(&f.pool).await.unwrap();
        assert_eq!(n, i64::from(restriction == "none"), "{restriction}");
        if restriction == "none" {
            // A previous project-owned call must consume the global quota too.
            sqlx::query("UPDATE memory_provider_policies SET policy=jsonb_set(policy,'{limits,requests_per_hour}','1'),revision=revision+1 WHERE scope_id=$1")
                .bind(g.binding_id).execute(&f.pool).await.unwrap();
            // The same memory is graded again at once to reach that quota.
            sqlx::query("UPDATE memory_usefulness_grading SET regrade_after=interval '0'")
                .execute(&f.pool)
                .await
                .unwrap();
            f.source = f
                .capture
                .register_attested(
                    &f.scope,
                    &f.fence,
                    AttestedSource {
                        session_id: Uuid::new_v4(),
                        observation: f.observation.clone(),
                        agent: "codex".into(),
                        client_version: VERSION,
                        run_id: None,
                        incarnation: Uuid::new_v4(),
                        lineage: Uuid::new_v4(),
                        excluded: false,
                        internal: false,
                    },
                )
                .await
                .unwrap();
            f.generation = Uuid::new_v4();
            lookup(&f, &g, session(&f).await).await;
            final_handoff(&f).await;
            assert_eq!(worker.dispatch_learning().await.unwrap(), 1);
            assert!(worker.run_one().await.unwrap());
            assert_eq!(adapter.calls.load(Ordering::SeqCst), 1);
            sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id) VALUES($1,$2,$3,1,$4)")
                .bind(g.tenant_id).bind(g.binding_id).bind(Uuid::new_v4()).bind(record.lineage_id).execute(&f.pool).await.unwrap();
            let dirty:i64=sqlx::query_scalar("SELECT count(*) FROM memory_provider_usage WHERE response IS NOT NULL OR request_mac IS NOT NULL").fetch_one(&f.pool).await.unwrap();
            assert_eq!(dirty, 0);
        }
    }
}

#[tokio::test]
async fn report_cutoff_prevents_late_project_capture_from_double_counting_global_session() {
    let f = fixture().await;
    let (g, _) = global(&f).await;
    let session = Uuid::new_v4();
    lookup(&f, &g, session).await;
    let cutoff = time::OffsetDateTime::now_utc();
    let q = Quality::new(f.capture.store.clone());
    let before = q.report_at(&g, &f.fence, cutoff).await.unwrap();
    assert_eq!(before["session_counts"]["without_capture"], 1);
    f.capture
        .register_attested(
            &f.scope,
            &f.fence,
            AttestedSource {
                session_id: session,
                observation: f.observation.clone(),
                agent: "codex".into(),
                client_version: VERSION,
                run_id: None,
                incarnation: Uuid::new_v4(),
                lineage: Uuid::new_v4(),
                excluded: false,
                internal: false,
            },
        )
        .await
        .unwrap();
    let after = q.report_at(&f.scope, &f.fence, cutoff).await.unwrap();
    let summary = crate::memory::quality::report::aggregate(&[before, after]);
    // The fixture's original captured session plus the global orphan at cutoff.
    assert_eq!(summary["session_counts"]["total"], 2);
    assert_eq!(summary["session_counts"]["without_capture"], 1);
    let reasons = summary["reasons"].as_array().unwrap();
    assert_eq!(
        reasons
            .iter()
            .filter(|r| r
                .as_str()
                .unwrap()
                .starts_with("Sessions without capture: 1 of 2."))
            .count(),
        1
    );
}

/// EX-300: a host derives one session id per binding, so the global half of a
/// lookup carries its own. Only the shared composition ties the two together.
async fn host_lookup(f: &Fixture, g: &Scope, project_session: Uuid, global_session: Uuid) -> Uuid {
    let project = recall(f).await;
    let global = lookup(f, g, global_session).await;
    let composition = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_recall_events(id,ticket_hash,account_id,binding_id,actor_id,client_event_id,automatic,expected_legs) VALUES($1,'fixture',$2,$3,$4,$5,true,2)")
        .bind(composition).bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(f.scope.actor_id).bind(Uuid::new_v4())
        .execute(&f.pool).await.unwrap();
    let id = |v: &Value| v["recall_id"].as_str().unwrap().parse::<Uuid>().unwrap();
    let linked =
        sqlx::query("UPDATE memory_retrieval_receipts SET composition_id=$1 WHERE id=ANY($2)")
            .bind(composition)
            .bind(vec![id(&project), id(&global)])
            .execute(&f.pool)
            .await
            .unwrap();
    assert_eq!(linked.rows_affected(), 2);
    assert_ne!(project_session, global_session);
    id(&global)
}
async fn queued(f: &Fixture, item: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM memory_feedback_judge_queue WHERE item_id=$1")
        .bind(item)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}
async fn eligible_grades(f: &Fixture, item: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM memory_feedback_eligible WHERE source='judged.v1' AND item_id=$1",
    )
    .bind(item)
    .fetch_one(&f.pool)
    .await
    .unwrap()
}
pub(super) async fn next_session(f: &mut Fixture) -> Uuid {
    let session_id = Uuid::new_v4();
    f.source = f
        .capture
        .register_attested(
            &f.scope,
            &f.fence,
            AttestedSource {
                session_id,
                observation: f.observation.clone(),
                agent: "codex".into(),
                client_version: VERSION,
                run_id: None,
                incarnation: Uuid::new_v4(),
                lineage: Uuid::new_v4(),
                excluded: false,
                internal: false,
            },
        )
        .await
        .unwrap();
    f.generation = Uuid::new_v4();
    session_id
}

#[tokio::test]
async fn global_half_of_a_host_lookup_is_graded_with_the_project_session() {
    let f = fixture().await;
    let project = import_memory(&f).await;
    let (g, record) = global(&f).await;
    let own = session(&f).await;
    let receipt = host_lookup(&f, &g, own, Uuid::new_v4()).await;
    // The same global memory shown to another session is not this session's.
    lookup(&f, &g, Uuid::new_v4()).await;
    final_handoff(&f).await;
    assert_eq!(queued(&f, &project.id).await, 1);
    let graded: Vec<Uuid> =
        sqlx::query_scalar("SELECT receipt_id FROM memory_feedback_judge_queue WHERE item_id=$1")
            .bind(&record.id)
            .fetch_all(&f.pool)
            .await
            .unwrap();
    assert_eq!(graded, [receipt]);
    let fake = UsefulnessJudge::new(0);
    let worker = worker(&f, fake.clone()).await;
    assert_eq!(worker.dispatch_learning().await.unwrap(), 2);
    assert!(worker.run_one().await.unwrap());
    assert!(worker.run_one().await.unwrap());
    assert_eq!(fake.calls.load(Ordering::SeqCst), 2);
    assert_eq!(eligible_grades(&f, &record.id).await, 1);
    assert_eq!(eligible_grades(&f, &project.id).await, 1);
    // Any excluded source of the project session withdraws both grades.
    sqlx::query("INSERT INTO memory_capture_sources(id,binding_id,actor_id,session_id,host_id,workspace_id,repository_id,observation,client_version,agent,run_id,source_kind,incarnation,lineage,excluded) SELECT gen_random_uuid(),binding_id,actor_id,session_id,host_id,workspace_id,repository_id,observation,client_version,agent,run_id,source_kind,gen_random_uuid(),gen_random_uuid(),true FROM memory_capture_sources WHERE id=$1")
        .bind(f.source).execute(&f.pool).await.unwrap();
    assert_eq!(eligible_grades(&f, &record.id).await, 0);
    assert_eq!(eligible_grades(&f, &project.id).await, 0);
}

#[tokio::test]
async fn global_half_of_a_host_lookup_adds_no_work_while_grading_is_off() {
    let f = fixture().await;
    import_memory(&f).await;
    let (g, record) = global(&f).await;
    sqlx::query("UPDATE memory_usefulness_grading SET enabled=false")
        .execute(&f.pool)
        .await
        .unwrap();
    host_lookup(&f, &g, session(&f).await, Uuid::new_v4()).await;
    final_handoff(&f).await;
    let rows: Vec<String> =
        sqlx::query_scalar("SELECT item_id FROM memory_feedback WHERE source='implicit.v2'")
            .fetch_all(&f.pool)
            .await
            .unwrap();
    assert_eq!(rows.len(), 1);
    assert_ne!(rows[0], record.id);
    assert_eq!(queue_count(&f).await, 0);
}

#[tokio::test]
async fn one_grade_covers_a_memory_until_it_is_due_again() {
    let mut f = fixture().await;
    let record = import_memory(&f).await;
    let fake = UsefulnessJudge::new(0);
    let worker = worker(&f, fake.clone()).await;
    let implicit = "SELECT count(*) FROM memory_feedback WHERE source='implicit.v2'";
    recall(&f).await;
    final_handoff(&f).await;
    assert_eq!(queued(&f, &record.id).await, 1);
    // Waiting for its grade: a second session does not ask again.
    next_session(&mut f).await;
    recall(&f).await;
    final_handoff(&f).await;
    assert_eq!(queued(&f, &record.id).await, 1);
    assert_eq!(worker.dispatch_learning().await.unwrap(), 1);
    assert!(worker.run_one().await.unwrap());
    // Graded: still covered, and the alarm does not call it a missing grade.
    next_session(&mut f).await;
    recall(&f).await;
    final_handoff(&f).await;
    assert_eq!(queued(&f, &record.id).await, 1);
    let observed: i64 = sqlx::query_scalar(implicit)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(observed, 3, "every session still records its observation");
    let covered: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_feedback WHERE source='implicit.v2' AND reason='grade_not_due'",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(covered, 2, "the two without a request say why");
    let missing: bool = sqlx::query_scalar(include_str!("../../quality/missing_grades.sql"))
        .bind(f.scope.binding_id)
        .bind(time::OffsetDateTime::now_utc() + time::Duration::hours(3))
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert!(!missing);
    // Two days later a helpful grade still covers it, a miss no longer does.
    let due = |signal: &'static str, days: i32| {
        let (pool, id, revision, tenant) = (
            f.pool.clone(),
            record.id.clone(),
            record.revision,
            f.scope.tenant_id,
        );
        async move {
            sqlx::query("UPDATE memory_feedback SET signal=$1,score=CASE WHEN $1='negative' THEN -1 ELSE 1 END,recorded_at=clock_timestamp()-make_interval(days=>$2) WHERE source='judged.v1'")
                .bind(signal).bind(days).execute(&pool).await.unwrap();
            sqlx::query_scalar::<_, bool>("SELECT memory_grade_due($1,$2,$3)")
                .bind(tenant)
                .bind(id)
                .bind(revision)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    assert!(!due("positive", 2).await);
    assert!(!due("negative", 0).await);
    assert!(due("negative", 2).await);
    assert!(due("positive", 8).await);
    next_session(&mut f).await;
    recall(&f).await;
    final_handoff(&f).await;
    assert_eq!(queued(&f, &record.id).await, 2);
    assert_eq!(worker.dispatch_learning().await.unwrap(), 1);
    assert!(worker.run_one().await.unwrap());
    assert_eq!(fake.calls.load(Ordering::SeqCst), 2);
}

#[path = "grade_coverage.rs"]
mod grade_coverage;
