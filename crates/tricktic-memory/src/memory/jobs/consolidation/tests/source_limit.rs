//! EX-290: a memory that already holds 200 sources cannot take another. An
//! equivalent proposal is then settled once, without attaching its source and
//! without asking the judge again.
use super::settle::{judge, relay, status};
use super::*;
use std::sync::atomic::Ordering;

const LIVE: &str = "Synthetic lesson: run the fixture importer with a dedicated scratch schema.";
const SAME: &str = "Synthetic lesson: run the fixture importer with one dedicated scratch schema.";

async fn save(f: &Fixture, content: &str) -> String {
    relay(f, content, false, json!({})).await.unwrap()["candidate"]["id"]
        .as_str()
        .unwrap()
        .to_string()
}
fn verdict(f: &Fixture, relationship: &str) {
    *f.fake.quality.lock().unwrap() =
        json!({"score":0.95,"reason":"Fixture verdict.","relationship":relationship});
}
/// One live memory holding `sources` distinct synthetic sources.
async fn live(f: &Fixture, sources: i64) -> String {
    let id = save(f, LIVE).await;
    judge(f).await;
    let item = status(f, &id).await.2.unwrap();
    fill(f, &item, sources).await;
    item
}
/// Give `item` more distinct synthetic sources, up to `sources` in all.
pub(super) async fn fill(f: &Fixture, item: &str, sources: i64) {
    sqlx::query("INSERT INTO memory_item_sources(tenant_id,item_id,id,incarnation_id,payload) SELECT s.tenant_id,s.item_id,'memsrc_fill_'||n,i.incarnation,s.payload||jsonb_build_object('id','memsrc_fill_'||n,'source_id','fill-'||n,'incarnation_id',i.incarnation) FROM (SELECT * FROM memory_item_sources WHERE item_id=$1 ORDER BY id LIMIT 1) s, generate_series(1,$2-(SELECT count(*) FROM memory_item_sources WHERE item_id=$1)) n, LATERAL (SELECT md5('fill-'||n)::uuid AS incarnation) i")
        .bind(item).bind(sources).execute(&f.pool).await.unwrap();
    assert_eq!(held(f, item).await.len() as i64, sources);
}
async fn held(f: &Fixture, item: &str) -> Vec<(String, Uuid)> {
    sqlx::query_as("SELECT id,incarnation_id FROM memory_item_sources WHERE item_id=$1 ORDER BY id")
        .bind(item)
        .fetch_all(&f.pool)
        .await
        .unwrap()
}
async fn version(f: &Fixture, item: &str) -> (Value, bool, Option<String>) {
    sqlx::query_as("SELECT payload,is_latest,successor_id FROM memory_item_versions WHERE id=$1")
        .bind(item)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}
async fn reviews(f: &Fixture, id: &str) -> Vec<(String, Value)> {
    sqlx::query_as("SELECT action,payload FROM memory_write_reviews WHERE candidate_id=$1 ORDER BY created_at,id")
        .bind(id)
        .fetch_all(&f.pool)
        .await
        .unwrap()
}
async fn payload(f: &Fixture, id: &str) -> Value {
    sqlx::query_scalar("SELECT payload FROM memory_write_candidates WHERE id=$1")
        .bind(id)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}
async fn waiting(f: &Fixture) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM memory_waiting_saves")
        .fetch_one(&f.pool)
        .await
        .unwrap()
}
fn calls(f: &Fixture) -> usize {
    f.fake.calls.load(Ordering::SeqCst)
}

#[tokio::test]
async fn full_source_list_settles_an_equivalent_save_after_one_judge_call() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let item = live(&f, 200).await;
    let (sources, before) = (held(&f, &item).await, version(&f, &item).await);
    verdict(&f, "equivalent");
    let id = save(&f, SAME).await;
    let proposal = payload(&f, &id).await;
    let start = calls(&f);
    judge(&f).await;
    judge(&f).await;
    assert_eq!(calls(&f) - start, 1, "a settled save is never judged again");
    assert_eq!(waiting(&f).await, 0);
    let (state, _, result, _) = status(&f, &id).await;
    assert_eq!((state.as_str(), result), ("rejected", None));
    let review = reviews(&f, &id).await;
    assert_eq!(review.len(), 1);
    assert_eq!(review[0].1["reason"], "equivalent_source_limit");
    assert_eq!(review[0].1["source_attached"], false);
    assert_eq!(review[0].1["target"], item);
    assert_eq!(review[0].1["correction"]["relationship"], "equivalent");
    // The live memory, its sources and the proposal are untouched.
    assert_eq!(held(&f, &item).await, sources);
    assert_eq!(version(&f, &item).await, before);
    assert_eq!(payload(&f, &id).await, proposal);
    let lineage: Uuid = proposal["proposal"]["record"]["lineage_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let derived: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_item_derivations WHERE parent=$1")
            .bind(lineage)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(derived, 0, "no derivation claims the unattached source");
    // The owner can still bring it back, as its own memory.
    let c: Candidate = serde_json::from_value(proposal).unwrap();
    let restored = f.restore(&c).await.unwrap();
    assert_eq!(restored["status"], "promoted");
    assert_ne!(restored["memory_item_id"], json!(item));
    assert_eq!(held(&f, &item).await, sources);
}

#[tokio::test]
async fn free_or_already_attached_sources_still_reinforce() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let item = live(&f, 199).await;
    verdict(&f, "equivalent");
    let id = save(&f, SAME).await;
    judge(&f).await;
    let (state, _, result, _) = status(&f, &id).await;
    assert_eq!((state.as_str(), result), ("merged", Some(item.clone())));
    assert_eq!(
        reviews(&f, &id).await[0].1["reason"],
        "equivalent_evidence_retained"
    );
    let full = held(&f, &item).await;
    assert_eq!(full.len(), 200);
    // A full list still accepts a proposal whose source it already holds.
    let f = Fixture::new().await;
    let item = live(&f, 199).await;
    verdict(&f, "equivalent");
    let id = save(&f, SAME).await;
    sqlx::query("INSERT INTO memory_item_sources(tenant_id,item_id,id,incarnation_id,payload) SELECT v.tenant_id,v.id,s->>'id',(s->>'incarnation_id')::uuid,s FROM memory_item_versions v,(SELECT payload#>'{proposal,sources,0}' s FROM memory_write_candidates WHERE id=$2) c WHERE v.id=$1")
        .bind(&item).bind(&id).execute(&f.pool).await.unwrap();
    let full = held(&f, &item).await;
    assert_eq!(full.len(), 200);
    judge(&f).await;
    let (state, _, result, _) = status(&f, &id).await;
    assert_eq!((state.as_str(), result), ("merged", Some(item.clone())));
    assert_eq!(held(&f, &item).await, full);
}

#[tokio::test]
async fn concurrent_equivalent_saves_share_the_last_free_place() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let item = live(&f, 199).await;
    verdict(&f, "equivalent");
    let ids = [save(&f, SAME).await, save(&f, SAME).await];
    sqlx::query("UPDATE memory_learning_queue SET available_at=clock_timestamp()")
        .execute(&f.pool)
        .await
        .unwrap();
    f.worker.dispatch_learning().await.unwrap();
    let (a, b) = tokio::join!(f.worker.run_one(), f.worker.run_one());
    a.unwrap();
    b.unwrap();
    judge(&f).await;
    let mut states = vec![];
    for id in &ids {
        states.push(status(&f, id).await.0);
        assert_eq!(reviews(&f, id).await.len(), 1);
    }
    states.sort();
    assert_eq!(states, ["merged", "rejected"]);
    assert_eq!(held(&f, &item).await.len(), 200);
    let settled = calls(&f);
    judge(&f).await;
    assert_eq!(calls(&f), settled);
    assert_eq!(waiting(&f).await, 0);
}

#[tokio::test]
async fn failed_judge_call_on_a_full_memory_stays_pending() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let item = live(&f, 200).await;
    verdict(&f, "equivalent");
    let id = save(&f, SAME).await;
    // A provider error is no verdict.
    f.fake.behavior.store(8, Ordering::SeqCst);
    sqlx::query("UPDATE memory_learning_queue SET available_at=clock_timestamp()")
        .execute(&f.pool)
        .await
        .unwrap();
    f.worker.dispatch_learning().await.unwrap();
    f.drain().await;
    assert_eq!(status(&f, &id).await.0, "pending");
    assert!(reviews(&f, &id).await.is_empty());
    assert_eq!(waiting(&f).await, 1);
    f.fake.behavior.store(0, Ordering::SeqCst);
    // Queues the failed job again; `judge` then makes it due.
    f.worker.dispatch_learning().await.unwrap();
    judge(&f).await;
    assert_eq!(status(&f, &id).await.0, "rejected");
    assert_eq!(held(&f, &item).await.len(), 200);
}

#[tokio::test]
async fn different_facts_beside_a_full_memory_are_not_settled_as_equivalent() {
    if skip() {
        return;
    }
    // Unrelated: saved as its own memory, as before.
    let f = Fixture::new().await;
    let item = live(&f, 200).await;
    let sources = held(&f, &item).await;
    *f.fake.quality.lock().unwrap() = json!({"score":0.9,"reason":"Fixture vote.",
        "by_target":{LIVE:{"score":0.0,"reason":"Fixture verdict.","relationship":"unrelated"}}});
    let id = save(&f, SAME).await;
    judge(&f).await;
    let (state, _, result, _) = status(&f, &id).await;
    assert_eq!(state, "promoted");
    assert_ne!(result, Some(item.clone()));
    assert_eq!(held(&f, &item).await, sources);
    // Contradicted: no successor can carry all these sources, so the save is
    // decided once with its own reason, and the owner can still restore it.
    let f = Fixture::new().await;
    let item = live(&f, 200).await;
    let before = version(&f, &item).await;
    verdict(&f, "contradicts");
    let id = save(&f, SAME).await;
    let start = calls(&f);
    judge(&f).await;
    judge(&f).await;
    assert_eq!(calls(&f) - start, 1);
    assert_eq!(status(&f, &id).await.0, "rejected");
    let review = reviews(&f, &id).await;
    assert_eq!(review.len(), 1);
    assert_eq!(review[0].1["reason"], "correction_source_limit");
    assert_eq!(version(&f, &item).await, before);
    let c: Candidate = serde_json::from_value(payload(&f, &id).await).unwrap();
    assert_eq!(f.restore(&c).await.unwrap()["status"], "promoted");
}

#[tokio::test]
async fn capture_of_a_known_lesson_finishes_when_the_memory_is_full() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let item = super::contradiction::memory(&f, "semantic", "Importer lesson", LIVE)
        .await
        .id;
    fill(&f, &item, 200).await;
    let sources = held(&f, &item).await;
    *f.fake.facts.lock().unwrap() = json!({"facts":[fact_with("Importer schema", LIVE)]});
    *f.fake.quality.lock().unwrap() =
        json!({"score":0.95,"reason":"same_lesson_1: The same synthetic lesson."});
    let job = f.submit(Options::default()).await;
    f.drain().await;
    assert_eq!(f.state(job).await.0, "succeeded");
    let decided: Vec<(String, String, Option<String>)> = sqlx::query_as("SELECT operation,reason,target_id FROM memory_consolidation_decisions WHERE job_id=$1 ORDER BY ordinal")
        .bind(job).fetch_all(&f.pool).await.unwrap();
    assert_eq!(
        decided,
        [(
            "noop".into(),
            "equivalent_source_limit".into(),
            Some(item.clone())
        )]
    );
    assert_eq!(held(&f, &item).await, sources);
}

#[tokio::test]
async fn write_time_duplicate_of_a_full_memory_is_settled_without_the_judge() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let item = live(&f, 200).await;
    let sources = held(&f, &item).await;
    let start = calls(&f);
    let saved = relay(&f, LIVE, true, json!({})).await.unwrap();
    let id = saved["candidate"]["id"].as_str().unwrap();
    assert_eq!(status(&f, id).await.0, "rejected");
    let review = reviews(&f, id).await;
    assert_eq!(review[0].1["reason"], "equivalent_source_limit");
    judge(&f).await;
    assert_eq!(calls(&f), start);
    assert_eq!(held(&f, &item).await, sources);
}
