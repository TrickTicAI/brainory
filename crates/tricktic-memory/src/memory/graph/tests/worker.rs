use super::*;
use crate::memory::jobs::{
    processing::entities::Entities,
    registry::{Failure, Registry},
    Worker,
};
struct Fake {
    calls: AtomicUsize,
    cloud: bool,
    delay: bool,
    started: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
#[async_trait::async_trait]
impl Model for Fake {
    fn cloud(&self) -> bool {
        self.cloud
    }
    fn timeout(&self) -> std::time::Duration {
        std::time::Duration::from_secs(10)
    }
    async fn call(
        &self,
        p: &Permit<'_>,
        surface: &str,
        input: &Value,
    ) -> std::result::Result<Value, Failure> {
        assert!(p.internal);
        assert_eq!(surface, "memory.distill");
        assert_eq!(input["mode"], "entities");
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.delay {
            self.started.notify_one();
            self.release.notified().await;
        }
        Ok(
            json!({"output":{"items":input["evidence"]["items"].as_array().unwrap().iter().map(|v|json!({"id":v["id"],"entities":[{"name":"Database","kind":"service","aliases":[]},{"name":"Service","kind":"service","aliases":[]}]})).collect::<Vec<_>>()}}),
        )
    }
}
fn worker(f: &Fixture, cloud: bool, delay: bool) -> (Worker, Arc<Fake>) {
    let model = Arc::new(Fake {
        calls: AtomicUsize::new(0),
        cloud,
        delay,
        started: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    });
    let mut registry = Registry::default();
    jobs::processing::register(&mut registry);
    Entities::new(f.graph.clone(), model.clone())
        .register(&mut registry)
        .unwrap();
    (
        Worker::new(f.pool.clone(), AuthoritySelection::OwnedFixture, registry),
        model,
    )
}
fn submission(f: &Fixture) -> Submission {
    Submission {
        version: 1,
        kind: "memory.entities".into(),
        reference: f.reference.clone(),
        payload: Value::Null,
        idempotency_key: Uuid::new_v4(),
    }
}
#[tokio::test]
async fn extraction_uses_admitted_model_and_never_creates_a_durable_fact() {
    if skip() {
        return;
    }
    let f = fixture().await;
    let (w, model) = worker(&f, false, false);
    let s = submission(&f);
    let receipt = w.submit(s.clone()).await.unwrap();
    assert_eq!(w.submit(s).await.unwrap().id, receipt.id);
    w.run_one().await.unwrap();
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        w.status(&f.scope, &f.fence, receipt.id)
            .await
            .unwrap()
            .state,
        "succeeded"
    );
    assert_eq!(
        f.page(Query::default(), "entities").await["entities"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM memory_item_versions WHERE binding_id=$1"
        )
        .bind(f.scope.binding_id)
        .fetch_one(&f.pool)
        .await
        .unwrap(),
        1
    );
    let (w2, cloud) = worker(&f, true, false);
    let receipt = w2.submit(submission(&f)).await.unwrap();
    w2.run_one().await.unwrap();
    assert_eq!(cloud.calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        w2.status(&f.scope, &f.fence, receipt.id)
            .await
            .unwrap()
            .state,
        "failed"
    );
}
#[tokio::test]
async fn ambiguous_extracted_alias_skips_only_that_name_without_retry() {
    if skip() {
        return;
    }
    let f = fixture().await;
    let mut seed_record = f.record.clone();
    seed_record.id = format!("mem_{}", Uuid::new_v4());
    seed_record.lineage_id = Uuid::new_v4();
    let mut seed = f.reference.clone();
    seed.sources = vec![f.add(seed_record).await];
    f.seed(&seed, &["Primary store", "Replica"]).await;
    sqlx::query("UPDATE memory_graph_memberships SET names=names || '[\"Database\"]'::jsonb")
        .execute(&f.pool)
        .await
        .unwrap();

    let (worker, model) = worker(&f, false, false);
    let receipt = worker.submit(submission(&f)).await.unwrap();
    worker.run_one().await.unwrap();
    assert_eq!(
        worker
            .status(&f.scope, &f.fence, receipt.id)
            .await
            .unwrap()
            .state,
        "succeeded"
    );
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT g.canonical_name FROM memory_graph_evidence e JOIN memory_graph_memberships m
         ON m.evidence_id=e.id JOIN memory_graph_entities g ON g.id=m.entity_id WHERE e.job_id=$1",
    )
    .bind(receipt.id)
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(names, ["Service"]);
    let links: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_graph_relations r JOIN memory_graph_evidence e
         ON e.id=r.evidence_id WHERE e.job_id=$1",
    )
    .bind(receipt.id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(links, 0);
}

#[tokio::test]
async fn erased_source_during_long_model_call_cannot_publish_or_resurrect_edges() {
    if skip() {
        return;
    }
    let f = fixture().await;
    let (w, model) = worker(&f, false, true);
    w.submit(submission(&f)).await.unwrap();
    let running = tokio::spawn(async move { w.run_one().await });
    tokio::time::timeout(std::time::Duration::from_secs(5), model.started.notified())
        .await
        .unwrap();
    f.erase(&f.reference.sources[0]).await;
    model.release.notify_one();
    let _ = running.await.unwrap();
    assert!(f.page(Query::default(), "entities").await["entities"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM memory_graph_relations")
            .fetch_one(&f.pool)
            .await
            .unwrap(),
        0
    );
}
#[tokio::test]
async fn read_only_pause_off_and_stale_egress_block_new_extraction() {
    if skip() {
        return;
    }
    let mut f = fixture().await;
    let (w, model) = worker(&f, false, false);
    for (mode, paused) in [("read_only", false), ("off", false), ("learn", true)] {
        sqlx::query("UPDATE memory_item_store_state SET mode=$2,paused=$3,policy_epochs=ARRAY[policy_epochs[1]+1,policy_epochs[2]+1,policy_epochs[3]+1] WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .bind(mode)
            .bind(paused)
            .execute(&f.pool)
            .await
            .unwrap();
        f.fence
            .policy_epochs
            .iter_mut()
            .for_each(|epoch| *epoch += 1);
        f.fence.mode = match mode {
            "off" => Mode::Off,
            "read_only" => Mode::ReadOnly,
            _ => Mode::Learn,
        };
        f.fence.paused = paused;
        assert!(w.submit(submission(&f)).await.is_err());
    }
    sqlx::query("UPDATE memory_item_store_state SET paused=false,policy_epochs=ARRAY[policy_epochs[1]+1,policy_epochs[2]+1,policy_epochs[3]+1] WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.paused = false;
    f.fence
        .policy_epochs
        .iter_mut()
        .for_each(|epoch| *epoch += 1);
    sqlx::query("UPDATE memory_job_egress SET revision=revision+1 WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(w.submit(submission(&f)).await.is_err());
    assert_eq!(model.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn provider_copy_inherits_ancestor_fences_before_graph_publication() {
    if skip() {
        return;
    }
    let mut f = fixture().await;
    let parent = f.reference.sources[0].clone();
    let mut derived = f.record.clone();
    derived.id = format!("mem_{}", Uuid::new_v4());
    derived.lineage_id = Uuid::new_v4();
    derived.lineage_parents = vec![parent.lineage];
    f.reference.sources = vec![f.add(derived).await];
    let (w, _) = worker(&f, false, false);
    let receipt = w.submit(submission(&f)).await.unwrap();
    w.run_one().await.unwrap();
    let effect = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_provider_usage(id,tenant_id,binding_id,actor_id,surface,assignment_revision,assignment,state,purpose,requests_reserved,reserved_microusd,lineages,incarnations,response,expires_at,job_id) VALUES($1,$2,$3,$4,'distill',1,'{}','succeeded','learning',1,0,$5,$6,'{\"copied\":\"Derived service\"}',now()+interval '1 hour',$7)")
        .bind(effect).bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(f.scope.actor_id).bind([f.reference.sources[0].lineage].as_slice()).bind([f.reference.sources[0].incarnation].as_slice()).bind(receipt.id).execute(&f.pool).await.unwrap();
    let lineages: Vec<Uuid> =
        sqlx::query_scalar("SELECT lineages FROM memory_provider_usage WHERE id=$1")
            .bind(effect)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(lineages.contains(&parent.lineage));
    let ledger = f.erase(&parent).await;
    let response: Option<Value> =
        sqlx::query_scalar("SELECT response FROM memory_provider_usage WHERE id=$1")
            .bind(effect)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(response.is_none());
    // Restore can reintroduce a receipt after the ledger insertion trigger ran.
    sqlx::query("INSERT INTO memory_graph_enrichment(job_id,tenant_id,binding_id,actor_id,lineages,incarnations,sensitivities) VALUES($1,$2,$3,$4,$5,$6,ARRAY['normal'])")
        .bind(receipt.id).bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(f.scope.actor_id).bind([parent.lineage].as_slice()).bind([parent.incarnation].as_slice()).execute(&f.pool).await.unwrap();
    use crate::memory::jobs::family::Family;
    assert!(!f
        .graph
        .verify_absent(&f.scope, &f.fence, ledger)
        .await
        .unwrap());
    assert!(f
        .graph
        .export_enrichment(&f.scope, &f.fence, None)
        .await
        .unwrap()["items"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(f
        .graph
        .erase_batch(&f.scope, &f.fence, ledger)
        .await
        .unwrap());
    assert!(f
        .graph
        .verify_absent(&f.scope, &f.fence, ledger)
        .await
        .unwrap());

    assert!(f
        .graph
        .export_enrichment(&f.scope, &f.fence, None)
        .await
        .unwrap()["items"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(f.page(Query::default(), "entities").await["entities"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn approved_versions_queue_entities_and_recall_only_current_evidence() {
    let f = fixture().await;
    let (w, model) = worker(&f, false, false);
    let replacement = f.record.clone();
    let edited = f
        .graph
        .store
        .edit(
            &f.scope,
            &f.fence,
            &f.record.id,
            Uuid::new_v4(),
            "graph-edit",
            crate::memory::store::items::Edit {
                expected_revision: replacement.revision,
                replacement,
                applicability_confirmation: None,
            },
        )
        .await
        .unwrap();
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_learning_queue WHERE kind='memory.entities' AND subject=$1 AND reference->'scope'=$2 AND reference->'fence'=$3")
        .bind(&edited.item_id).bind(json!(f.scope)).bind(json!(f.fence)).fetch_one(&f.pool).await.unwrap();
    assert_eq!(queued, 1);
    assert_eq!(
        w.dispatch_learning().await.unwrap(),
        0,
        "no model assignment, no submission"
    );
    sqlx::query("INSERT INTO memory_provider_assignments(binding_id,surface,revision,active) VALUES($1,'memory.distill',1,'{\"state\":\"model\"}')")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    w.dispatch_learning().await.unwrap();
    while w.run_one().await.unwrap() {}
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);
    let mut a = f
        .graph
        .store
        .access(&f.scope, &f.fence, "recall", false)
        .await
        .unwrap();
    let graph = crate::memory::graph::recall_context(&mut a, &edited.item_id, None, None)
        .await
        .unwrap();
    assert_eq!(graph["entities"].as_array().unwrap().len(), 2);
    assert_eq!(graph["links"].as_array().unwrap().len(), 1);
    assert_eq!(graph["entities"][0]["trust_tier"], "derived_untrusted");
    assert!(
        crate::memory::graph::recall_context(&mut a, &f.record.id, None, None)
            .await
            .unwrap()["entities"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    a.commit().await.unwrap();
}
