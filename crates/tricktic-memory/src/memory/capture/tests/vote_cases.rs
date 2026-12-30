//! EX-300: every way a vote in the cached global ranking ends or returns, on
//! main's schema and on this one. No case may be worse than before.
use sqlx::{Connection, PgConnection};
use std::borrow::Cow;

/// Three automatic lookups of one owner. Each has its own project session with
/// a final handoff, and shows one global memory.
const SEED: &str = "
INSERT INTO users(id,display_name) VALUES(md5('u')::uuid,'synthetic');
INSERT INTO memory_facade_authorities(id,installation_id,base_url,epoch) VALUES(md5('a')::uuid,gen_random_uuid(),'fixture',1);
INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES(md5('t')::uuid,md5('u')::uuid,md5('a')::uuid,'fixture');
INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id)
 VALUES(md5('p')::uuid,md5('t')::uuid,md5('repo')::uuid,'project','p'),(md5('g')::uuid,md5('t')::uuid,NULL,'global_user','g');
INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at)
 SELECT gen_random_uuid(),id,md5('actor')::uuid,'owner',gen_random_uuid(),ARRAY['recall','memory.mark_useful'],ARRAY['normal'],false,now()+interval '1 day' FROM memory_facade_bindings;
INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,mode) SELECT id,true,'{1}',1,'learn' FROM memory_facade_bindings;
CREATE TEMP TABLE legs AS SELECT 'item'||i AS item,gen_random_uuid() AS source,gen_random_uuid() AS session,gen_random_uuid() AS admission,
 gen_random_uuid() AS handoff,gen_random_uuid() AS event,gen_random_uuid() AS project_receipt,gen_random_uuid() AS global_receipt,
 md5('actor')::uuid AS actor,md5('t')::uuid AS account,md5('p')::uuid AS p,md5('g')::uuid AS g FROM generate_series(1,3) i;
INSERT INTO memory_item_versions(tenant_id,binding_id,id,lineage_id,revision,recorded_from,created_at,is_latest,status,sensitivity,applicability_key,payload)
 SELECT account,g,item,gen_random_uuid(),1,now(),now(),true,'active','normal',gen_random_uuid(),
 '{\"title\":\"synthetic\",\"valid_from\":\"2025-01-01\",\"trust_tier\":\"owner\",\"review_status\":\"approved\",\"instruction_risk\":\"low\",\"applicability\":{\"kind\":\"owner_preference\"}}' FROM legs;
INSERT INTO memory_capture_sources(id,binding_id,actor_id,session_id,host_id,workspace_id,repository_id,observation,agent,incarnation,lineage)
 SELECT source,p,actor,session,gen_random_uuid(),gen_random_uuid(),md5('repo')::uuid,'{}','codex',gen_random_uuid(),gen_random_uuid() FROM legs;
INSERT INTO memory_capture_admissions(id,source_id,generation,start_offset,end_offset,fence,scope,credential_id,observation,expires_at)
 SELECT admission,source,gen_random_uuid(),0,1,'{}','{}',gen_random_uuid(),'{}',now()+interval '1 day' FROM legs;
INSERT INTO memory_capture_handoffs(id,source_id,admission_id,generation,start_offset,end_offset,phase,payload)
 SELECT handoff,source,admission,gen_random_uuid(),0,1,'final','{}' FROM legs;
INSERT INTO memory_recall_events(id,ticket_hash,account_id,binding_id,actor_id,client_event_id,automatic,expected_legs,acknowledged_at)
 SELECT event,'fixture',account,p,actor,gen_random_uuid(),true,2,now() FROM legs;
INSERT INTO memory_retrieval_receipts(id,binding_id,actor_id,purpose,source_revision,session_id,composition_id,learning_allowed,selection,hook,confirmed_at,emitted_positions)
 SELECT project_receipt,p,actor,'recall',1,session,event,true,'[]'::jsonb,true,now(),'{}'::int[] FROM legs
 UNION ALL SELECT global_receipt,g,actor,'recall',1,session,event,true,jsonb_build_array(jsonb_build_object('id',item,'revision',1)),true,now(),'{1}' FROM legs;
INSERT INTO memory_recall_event_legs(event_id,binding_id,actor_id,session_id,grant_revision,binding_revision,fence)
 SELECT r.composition_id,r.binding_id,r.actor_id,r.session_id,1,1,jsonb_build_object('policy_epochs',s.policy_epochs,'permission_revision',s.permission_revision,'deletion_watermark',s.deletion_watermark)
 FROM memory_retrieval_receipts r JOIN memory_item_store_state s USING(binding_id);
";
/// The global half gets its own session id, as a host derives one per binding.
const OWN_SESSION: &str = "
UPDATE memory_retrieval_receipts SET session_id=gen_random_uuid() WHERE binding_id=md5('g')::uuid;
UPDATE memory_recall_event_legs l SET session_id=r.session_id FROM memory_retrieval_receipts r WHERE r.composition_id=l.event_id AND r.binding_id=l.binding_id;";
/// The agent asked for the lookup; no host confirmed its output.
const ASKED: &str =
    "UPDATE memory_retrieval_receipts SET hook=false,confirmed_at=NULL,emitted_positions=NULL;";

fn feedback(source: &str, signal: &str) -> String {
    let handoff = if ["explicit.v1", "repeat_recall.v1"].contains(&source) {
        "NULL"
    } else {
        "handoff"
    };
    format!("INSERT INTO memory_feedback(id,binding_id,tenant_id,receipt_id,item_id,item_revision,source,signal,score,actor_id,handoff_id) SELECT gen_random_uuid(),g,account,global_receipt,item,1,'{source}','{signal}',CASE '{signal}' WHEN 'unknown' THEN 0 ELSE 1 END,actor,{handoff} FROM legs;")
}
fn register(actor: &str, excluded: bool) -> String {
    format!("INSERT INTO memory_capture_sources(id,binding_id,actor_id,session_id,host_id,workspace_id,repository_id,observation,agent,incarnation,lineage,excluded) SELECT gen_random_uuid(),binding_id,{actor},session_id,host_id,workspace_id,repository_id,observation,agent,gen_random_uuid(),gen_random_uuid(),{excluded} FROM memory_capture_sources;")
}
/// Name, what happens before the ranking is cached, and the measured statement.
fn actions() -> Vec<(&'static str, &'static str, String)> {
    let exclude = "UPDATE memory_capture_sources SET excluded=true;";
    vec![
        ("exclude the sessions", "", exclude.into()),
        ("lift the exclusion", exclude, "UPDATE memory_capture_sources SET excluded=false;".into()),
        ("register again, excluded", "", register("actor_id", true)),
        ("another agent, excluded", "", register("gen_random_uuid()", true)),
        ("erase one session", "", "INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id) SELECT md5('t')::uuid,s.binding_id,gen_random_uuid(),1,s.lineage FROM memory_capture_sources s ORDER BY s.id LIMIT 1;".into()),
        ("invalidate the project receipts", "", "UPDATE memory_retrieval_receipts SET invalidated=true WHERE binding_id=md5('p')::uuid;".into()),
        ("register again, allowed", "", register("actor_id", false)),
        ("ordinary source update", "", "UPDATE memory_capture_sources SET last_seen=clock_timestamp();".into()),
    ]
}

/// Votes before and after, how far the global snapshot moved, and whether the
/// cached global ranking survived.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Outcome {
    before: i64,
    after: i64,
    moved: i64,
    cached: bool,
}
impl std::fmt::Display for Outcome {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let cache = if self.cached { "kept" } else { "gone" };
        write!(
            out,
            "{}>{} +{} {cache}",
            self.before, self.after, self.moved
        )
    }
}
async fn state(tx: &mut PgConnection) -> (i64, i64, i64) {
    sqlx::query_as("SELECT (SELECT count(*) FROM memory_feedback_votes WHERE binding_id=s.binding_id),s.snapshot_revision,(SELECT count(*) FROM memory_retrieval_cache c WHERE c.binding_id=s.binding_id) FROM memory_item_store_state s WHERE s.binding_id=md5('g')::uuid")
        .fetch_one(tx).await.unwrap()
}
async fn measure(db: &mut PgConnection, vote: &str, prepare: &str, action: &str) -> Outcome {
    let mut tx = db.begin().await.unwrap();
    let cache = "INSERT INTO memory_retrieval_cache(binding_id,cache_key,selection,expires_at) VALUES(md5('g')::uuid,'fixture','{}',now()+interval '30 seconds');";
    sqlx::raw_sql(&format!("{vote}{prepare}{cache}"))
        .execute(&mut *tx)
        .await
        .unwrap();
    let (before, revision, cached) = state(&mut tx).await;
    assert_eq!(cached, 1);
    sqlx::raw_sql(action).execute(&mut *tx).await.unwrap();
    let (after, moved, cached) = state(&mut tx).await;
    // The checker is off: nothing here may ask for a grade.
    let asked: (bool, i64, i64, i64) = sqlx::query_as("SELECT enabled,(SELECT count(*) FROM memory_feedback_judge_queue),(SELECT count(*) FROM memory_jobs),(SELECT count(*) FROM memory_provider_usage) FROM memory_usefulness_grading")
        .fetch_one(&mut *tx).await.unwrap();
    assert_eq!(asked, (false, 0, 0, 0));
    tx.rollback().await.unwrap();
    Outcome {
        before,
        after,
        moved: moved - revision,
        cached: cached == 1,
    }
}
async fn schema(before: i64) -> (PgConnection, crate::db::scratch::ScratchDatabase) {
    static ALL: sqlx::migrate::Migrator = sqlx::migrate!("../../migrations");
    let scratch = crate::db::scratch::ScratchDatabase::create("votes").await;
    let mut db = PgConnection::connect(scratch.url()).await.unwrap();
    let selected = ALL.iter().filter(|m| m.version < before).cloned().collect();
    sqlx::migrate::Migrator {
        migrations: Cow::Owned(selected),
        ignore_missing: false,
        locking: true,
        no_tx: false,
    }
    .run(&mut db)
    .await
    .unwrap();
    sqlx::raw_sql(SEED).execute(&mut db).await.unwrap();
    (db, scratch)
}

/// Deliveries and their feedback, then per action the outcome on main's schema
/// and on this one. Main counts no linked grade, so those rows start at zero.
type Row = (&'static str, String, [(&'static str, &'static str); 8]);
fn table() -> Vec<Row> {
    let auto = |source: &str, signal: &str| format!("{OWN_SESSION}{}", feedback(source, signal));
    vec![
        (
            "explicit, automatic, own session",
            auto("explicit.v1", "positive"),
            [
                ("3>0 +0 kept", "3>0 +1 gone"),
                ("0>3 +0 kept", "0>3 +1 gone"),
                ("3>0 +0 kept", "3>0 +1 gone"),
                ("3>3 +0 kept", "3>3 +0 kept"),
                ("3>2 +0 kept", "3>2 +1 gone"),
                ("3>0 +0 kept", "3>0 +1 gone"),
                ("3>3 +0 kept", "3>3 +0 kept"),
                ("3>3 +0 kept", "3>3 +0 kept"),
            ],
        ),
        (
            "explicit, automatic, same session",
            feedback("explicit.v1", "positive"),
            [
                ("3>0 +3 gone", "3>0 +4 gone"),
                ("0>3 +0 kept", "0>3 +1 gone"),
                ("3>0 +0 kept", "3>0 +1 gone"),
                ("3>3 +0 kept", "3>3 +0 kept"),
                ("3>2 +2 gone", "3>2 +3 gone"),
                ("3>0 +0 kept", "3>0 +1 gone"),
                ("3>3 +0 kept", "3>3 +0 kept"),
                ("3>3 +0 kept", "3>3 +0 kept"),
            ],
        ),
        (
            "judged, automatic, own session (linked)",
            auto("judged.v1", "positive"),
            [
                ("0>0 +0 kept", "3>0 +1 gone"),
                ("0>0 +0 kept", "0>3 +1 gone"),
                ("0>0 +0 kept", "3>0 +1 gone"),
                ("0>0 +0 kept", "3>0 +1 gone"),
                ("0>0 +0 kept", "3>2 +1 gone"),
                ("0>0 +0 kept", "3>0 +1 gone"),
                ("0>0 +0 kept", "3>3 +0 kept"),
                ("0>0 +0 kept", "3>3 +0 kept"),
            ],
        ),
        (
            "judged, automatic, same session",
            feedback("judged.v1", "positive"),
            [
                ("3>0 +3 gone", "3>0 +4 gone"),
                ("0>3 +0 kept", "0>3 +1 gone"),
                ("3>0 +0 kept", "3>0 +1 gone"),
                ("3>3 +0 kept", "3>3 +0 kept"),
                ("3>2 +2 gone", "3>2 +3 gone"),
                ("3>0 +0 kept", "3>0 +1 gone"),
                ("3>3 +0 kept", "3>3 +0 kept"),
                ("3>3 +0 kept", "3>3 +0 kept"),
            ],
        ),
        (
            "judged, asked, own session (linked)",
            format!("{ASKED}{}", auto("judged.v1", "positive")),
            [
                ("0>0 +0 kept", "3>0 +1 gone"),
                ("0>0 +0 kept", "0>3 +1 gone"),
                ("0>0 +0 kept", "3>0 +1 gone"),
                ("0>0 +0 kept", "3>0 +1 gone"),
                ("0>0 +0 kept", "3>2 +1 gone"),
                ("0>0 +0 kept", "3>0 +1 gone"),
                ("0>0 +0 kept", "3>3 +0 kept"),
                ("0>0 +0 kept", "3>3 +0 kept"),
            ],
        ),
        (
            "judged, asked, same session",
            format!("{ASKED}{}", feedback("judged.v1", "positive")),
            [
                ("3>0 +3 gone", "3>0 +4 gone"),
                ("0>3 +0 kept", "0>3 +1 gone"),
                ("3>0 +0 kept", "3>0 +1 gone"),
                ("3>3 +0 kept", "3>3 +0 kept"),
                ("3>2 +2 gone", "3>2 +3 gone"),
                ("3>3 +0 kept", "3>3 +0 kept"),
                ("3>3 +0 kept", "3>3 +0 kept"),
                ("3>3 +0 kept", "3>3 +0 kept"),
            ],
        ),
        (
            "judged unknown, own session",
            auto("judged.v1", "unknown"),
            [
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
            ],
        ),
        (
            "implicit, own session",
            auto("implicit.v2", "positive"),
            [
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
            ],
        ),
        (
            "implicit, same session",
            feedback("implicit.v2", "positive"),
            [
                ("0>0 +3 gone", "0>0 +3 gone"),
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +2 gone", "0>0 +2 gone"),
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
            ],
        ),
        (
            "repeat, same session",
            feedback("repeat_recall.v1", "positive"),
            [
                ("0>0 +3 gone", "0>0 +3 gone"),
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +2 gone", "0>0 +2 gone"),
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
            ],
        ),
        (
            "no feedback, own session",
            OWN_SESSION.into(),
            [
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
                ("0>0 +0 kept", "0>0 +0 kept"),
            ],
        ),
    ]
}

#[tokio::test]
async fn no_vote_change_leaves_a_stale_global_ranking_and_none_is_worse_than_before() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let ((mut old, _a), (mut new, _b)) =
        tokio::join!(schema(20261225030000), schema(20261225030001));
    let mut wrong = vec![];
    for (shape, vote, expected) in table() {
        for ((action, prepare, statement), expected) in actions().into_iter().zip(expected) {
            let (main, here) = tokio::join!(
                measure(&mut old, &vote, prepare, &statement),
                measure(&mut new, &vote, prepare, &statement)
            );
            let case = format!("{shape} | {action} | {main} | {here}");
            if (main.to_string(), here.to_string()) != (expected.0.into(), expected.1.into()) {
                wrong.push(format!("differs: {case}"));
            }
            // A changed vote always drops the ranking, and so does all that did before.
            if here.cached && (here.before != here.after || !main.cached) {
                wrong.push(format!("stale: {case}"));
            }
            // An unchanged vote keeps it where it was kept before.
            if !here.cached && here.before == here.after && main.cached {
                wrong.push(format!("needless: {case}"));
            }
            // The added triggers move the ranking once, and only for real votes.
            let votes = here.before.max(here.after) > 0;
            if here.moved < main.moved || here.moved > main.moved + i64::from(votes) {
                wrong.push(format!("moved: {case}"));
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    // The function and trigger that were there before are still the same.
    let kept = "SELECT pg_get_functiondef(tgfoid)||pg_get_triggerdef(oid) FROM pg_trigger WHERE tgname='memory_feedback_source_changed'";
    let main: String = sqlx::query_scalar(kept).fetch_one(&mut old).await.unwrap();
    let here: String = sqlx::query_scalar(kept).fetch_one(&mut new).await.unwrap();
    assert_eq!(main, here);
}
