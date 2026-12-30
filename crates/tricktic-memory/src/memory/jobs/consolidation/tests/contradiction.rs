//! EX-171: a new fact that contradicts a current memory replaces it instead
//! of being saved beside it; anything else is saved as before.
use super::settle::{judge, relay, status};
use super::*;

const OLD: &str = "Deploys of the worker service run from the release pipeline on host alpha-1 through deploy.sh.";
const NEW: &str =
    "Deploys of the worker service run from the release pipeline on host beta-2 through ship.sh.";
const OTHER: &str = "Deploys of the worker service run from the release pipeline and are announced in the release channel.";

pub(super) async fn memory(f: &Fixture, kind: &str, title: &str, content: &str) -> Record {
    let mut record = f.record.clone();
    record.kind = kind.into();
    record.title = title.into();
    record.content = content.into();
    record.summary = content.into();
    record.scope_type = f.scope.scope_type.clone();
    record.scope_id = f.scope.upstream_project_id.clone();
    let source = f.add(record.clone()).await;
    record.id = source.id;
    record.lineage_id = source.lineage;
    record
}
async fn head(f: &Fixture, lineage: Uuid) -> (Record, i64) {
    let (payload, versions): (Value, i64) = sqlx::query_as("SELECT payload,(SELECT count(*) FROM memory_item_versions h WHERE h.lineage_id=v.lineage_id) FROM memory_item_versions v WHERE lineage_id=$1 AND is_latest")
        .bind(lineage).fetch_one(&f.pool).await.unwrap();
    (serde_json::from_value(payload).unwrap(), versions)
}
async fn current_with(f: &Fixture, phrase: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM memory_item_versions WHERE is_latest AND status='active' AND position($1 in payload->>'content')>0")
        .bind(phrase).fetch_one(&f.pool).await.unwrap()
}
fn votes(old: &str, score: f64) -> Value {
    json!({"score":0.0,"reason":"x","relationship":"unrelated",
        "by_target":{"Deploy route":{"score":score,"reason":"x","relationship":old}}})
}
/// One consolidation run that distils `NEW`, up to its queued comparison.
async fn consolidate(f: &Fixture, quality: f64) -> Candidate {
    *f.fake.facts.lock().unwrap() = json!({"facts":[fact_with("Deploy route moved", NEW)]});
    *f.fake.quality.lock().unwrap() = json!({"score":quality,"reason":"Fixture vote."});
    f.submit(Options::default()).await;
    f.drain().await;
    let value: Value = sqlx::query_scalar(
        "SELECT payload FROM memory_write_candidates WHERE payload#>>'{proposal,record,content}'=$1",
    )
    .bind(NEW)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    serde_json::from_value(value).unwrap()
}

#[test]
fn the_fixture_pair_is_close_in_wording_and_differs_in_identifiers() {
    assert!(reconcile::similarity(OLD, NEW) >= conflict::SIMILARITY);
    assert!(reconcile::similarity(OLD, NEW) < 0.92);
    assert!(reconcile::similarity(OTHER, NEW) >= conflict::SIMILARITY);
    assert!(
        !crate::memory::quality::criteria::memory_duplicate_identifiers_match(OLD, NEW),
        "before EX-171 this pair was saved side by side"
    );
}

#[test]
fn one_vote_per_compared_memory_is_required() {
    let vote = |id: &str| json!({"id":id,"score":0.9,"reason":"contradicts: x","relationship":"contradicts"});
    assert_eq!(
        wire::corrections(json!({"output":{"results":[vote("fact")]}}), 1)
            .unwrap()
            .len(),
        1
    );
    let two = json!({"output":{"results":[vote("fact-1"),vote("fact-0")]}});
    assert_eq!(wire::corrections(two.clone(), 2).unwrap().len(), 2);
    assert!(wire::corrections(two, 3).is_err());
    for bad in [
        json!({"output":{"results":[vote("fact-0"),vote("fact-0")]}}),
        json!({"output":{"results":[vote("fact"),vote("fact-1")]}}),
    ] {
        assert!(wire::corrections(bad, 2).is_err());
    }
}

#[tokio::test]
async fn a_consolidated_fact_that_contradicts_a_current_memory_replaces_it() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let old = memory(&f, "semantic", "Deploy route", OLD).await;
    let other = memory(&f, "semantic", "Deploy announcement", OTHER).await;
    let c = consolidate(&f, 0.9).await;
    // Not saved yet: both close memories wait for the judge's comparison.
    assert_eq!(status(&f, &c.id).await.0, "pending");
    assert_eq!(current_with(&f, "beta-2").await, 0);
    let (operation, reason, compared): (String, String, i32) = sqlx::query_as(
        "SELECT operation,reason,jsonb_array_length(payload#>'{conflict_check,targets}') FROM memory_consolidation_decisions WHERE candidate_id=$1",
    )
    .bind(&c.id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(
        (operation.as_str(), reason.as_str(), compared),
        ("add", "possible_contradiction", 2)
    );

    *f.fake.quality.lock().unwrap() = votes("contradicts", 0.9);
    judge(&f).await;
    let (state, owner, result, _) = status(&f, &c.id).await;
    assert_eq!((state.as_str(), owner), ("promoted", false));
    // The old memory's line continues with the new fact; nothing is erased.
    let (new, versions) = head(&f, old.lineage_id).await;
    assert_eq!(Some(new.id.as_str()), result.as_deref());
    assert_eq!((new.revision, versions), (2, 2));
    assert_eq!(new.predecessor_id.as_deref(), Some(old.id.as_str()));
    assert_eq!(new.content, NEW);
    assert_eq!(
        new.metadata["formation_transition"]["relationship"],
        "contradicts"
    );
    assert_eq!(
        new.metadata["automatic_decision"]["conflict_check"]["outcome"],
        "replaced"
    );
    let kept: String =
        sqlx::query_scalar("SELECT payload->>'content' FROM memory_item_versions WHERE id=$1")
            .bind(&old.id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(kept, OLD);
    assert_eq!(current_with(&f, "alpha-1").await, 0);
    assert_eq!(current_with(&f, "beta-2").await, 1);
    // The memory that was only close in wording is untouched.
    let (untouched, versions) = head(&f, other.lineage_id).await;
    assert_eq!((untouched.id, versions), (other.id, 1));
}

#[tokio::test]
async fn a_fact_that_contradicts_nothing_is_saved_as_it_would_have_been() {
    if skip() {
        return;
    }
    for (quality, relationship, midband) in [
        (0.9, "refines", false),
        (0.6, "unrelated", true),
        (0.9, "contradicts", false),
    ] {
        let f = Fixture::new().await;
        let old = memory(&f, "semantic", "Deploy route", OLD).await;
        let c = consolidate(&f, quality).await;
        assert_eq!(status(&f, &c.id).await.0, "pending");
        // An unconfident contradiction changes nothing either.
        let score = match relationship {
            "unrelated" => 0.0,
            "contradicts" => 0.6,
            _ => 0.9,
        };
        *f.fake.quality.lock().unwrap() = votes(relationship, score);
        judge(&f).await;
        let (state, _, result, _) = status(&f, &c.id).await;
        assert_eq!(state, "promoted", "{relationship}");
        let (saved, versions) = head(&f, c.proposal.record.lineage_id).await;
        assert_eq!(Some(saved.id.as_str()), result.as_deref());
        assert_eq!((saved.content.as_str(), versions), (NEW, 1));
        assert_eq!(saved.trust_tier, "derived_trusted");
        assert_eq!(
            crate::memory::candidates::settle::midband(&saved),
            midband,
            "{relationship}"
        );
        let (kept, versions) = head(&f, old.lineage_id).await;
        assert_eq!((kept.id, kept.content.as_str(), versions), (old.id, OLD, 1));
    }
}

/// EX-290: the replacement would carry more than 200 sources. The check never
/// costs a fact, so it is saved once and nothing is judged again.
#[tokio::test]
async fn a_contradicted_memory_with_a_full_source_list_does_not_trap_the_fact() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let old = memory(&f, "semantic", "Deploy route", OLD).await;
    super::source_limit::fill(&f, &old.id, 200).await;
    // A midband fact records the outcome of its check on the saved memory.
    let c = consolidate(&f, 0.6).await;
    *f.fake.quality.lock().unwrap() = votes("contradicts", 0.9);
    judge(&f).await;
    let calls = f.fake.calls.load(Ordering::SeqCst);
    judge(&f).await;
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls);
    let (state, _, result, _) = status(&f, &c.id).await;
    assert_eq!(state, "promoted");
    let (saved, _) = head(&f, c.proposal.record.lineage_id).await;
    assert_eq!(Some(saved.id.as_str()), result.as_deref());
    assert_eq!(
        saved.metadata["automatic_decision"]["conflict_check"]["outcome"],
        "source_limit"
    );
    let (kept, versions) = head(&f, old.lineage_id).await;
    assert_eq!((kept.id, versions), (old.id, 1));
}

#[tokio::test]
async fn a_compared_memory_that_changed_since_is_not_replaced() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let old = memory(&f, "semantic", "Deploy route", OLD).await;
    let c = consolidate(&f, 0.9).await;
    // The owner archives it before the judge runs.
    let mut archived = head(&f, old.lineage_id).await.0;
    archived.status = "archived".into();
    f.store
        .edit(
            &f.scope,
            &f.fence,
            &old.id,
            Uuid::new_v4(),
            "archive",
            crate::memory::store::items::Edit {
                expected_revision: 1,
                replacement: archived,
                applicability_confirmation: None,
            },
        )
        .await
        .unwrap();
    let calls = f.fake.calls.load(Ordering::SeqCst);
    *f.fake.quality.lock().unwrap() = votes("contradicts", 0.9);
    judge(&f).await;
    assert_eq!(status(&f, &c.id).await.0, "promoted");
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls, "no model call");
    assert_eq!(head(&f, c.proposal.record.lineage_id).await.0.content, NEW);
    let (kept, versions) = head(&f, old.lineage_id).await;
    assert_eq!((kept.status.as_str(), versions), ("archived", 2));
}

async fn runtime_status(f: &Fixture) -> axum::http::StatusCode {
    use tower::ServiceExt;
    crate::memory::jobs::startup::beat(&f.pool, Uuid::new_v4())
        .await
        .unwrap();
    crate::memory::service::Authority::new(f.pool.clone())
        .router()
        .oneshot(
            axum::http::Request::get("/health/runtime")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
}

#[tokio::test]
async fn long_session_conflict_check_settles_in_one_pass_and_restores_runtime_health() {
    use axum::http::StatusCode;
    for invalid in [false, true] {
        let mut f = Fixture::new().await;
        let (reference, _) = f.capture_with(&"\"run\"\n".repeat(4500)).await;
        let handoff = reference.sources[0].id.parse::<Uuid>().unwrap();
        let observation =
            sqlx::query_scalar("SELECT observation FROM memory_capture_handoffs WHERE id=$1")
                .bind(handoff)
                .fetch_one(&f.pool)
                .await
                .unwrap();
        f.reference = reference;
        let mut target = f.record.clone();
        target.applicability = crate::memory::capture::applicability(observation).unwrap();
        target.provenance_completeness = Completeness::Verified;
        target.sensitivity = "normal".into();
        target.kind = "semantic".into();
        target.title = "Deploy route".into();
        target.content = OLD.into();
        target.summary = if invalid {
            "Extra deployment details. ".repeat(5000)
        } else {
            OLD.into()
        };
        let old = f.add(target).await;
        let c = consolidate(&f, 0.6).await;
        let excerpt = c.proposal.sources[0].excerpt_ref.as_ref().unwrap();
        assert!((39_000..43_000).contains(&excerpt.len()));
        assert_eq!(status(&f, &c.id).await.0, "pending");
        sqlx::query("UPDATE memory_learning_queue SET created_at=clock_timestamp()-interval '1 day',available_at=clock_timestamp() WHERE subject=$1")
            .bind(&c.id).execute(&f.pool).await.unwrap();
        assert_eq!(runtime_status(&f).await, StatusCode::SERVICE_UNAVAILABLE);
        let calls = f.fake.calls.load(Ordering::SeqCst);
        *f.fake.quality.lock().unwrap() = votes("contradicts", 0.9);
        f.worker.dispatch_saves().await.unwrap();
        f.drain().await;
        assert_eq!(status(&f, &c.id).await.0, "promoted");
        if invalid {
            assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls);
            let saved = head(&f, c.proposal.record.lineage_id).await.0;
            assert_eq!(saved.content, NEW);
            assert!(crate::memory::candidates::settle::midband(&saved));
            assert_eq!(
                saved.metadata["automatic_decision"]["conflict_check"],
                json!({"outcome":"not_checked","reason":"judge_request_invalid"})
            );
            assert_eq!(head(&f, old.lineage).await.1, 1);
        } else {
            assert_eq!(f.fake.calls.load(Ordering::SeqCst), calls + 1);
            let (saved, versions) = head(&f, old.lineage).await;
            assert_eq!((saved.content.as_str(), versions), (NEW, 2));
        }
        assert_eq!(f.count("memory_waiting_saves").await, 0);
        assert_eq!(runtime_status(&f).await, StatusCode::NO_CONTENT);
    }
}

/// EX-295: this save takes the project's row before it reads anything, so its memory
/// carries the number of the writer it waited for and not the one from before. The previous
/// release took the row only at the end; for it the trigger waits (`retrieval/tests/saved_at.rs`).
#[tokio::test]
async fn a_fact_saved_without_its_judge_carries_the_number_it_waited_for() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let c = {
        memory(&f, "semantic", "Deploy route", OLD).await;
        consolidate(&f, 0.9).await
    };
    sqlx::query(
        "UPDATE memory_learning_queue SET expires_at=clock_timestamp()-interval '1 second'",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    let mut other = f.pool.begin().await.unwrap();
    let (pid, number): (i32, i64) = sqlx::query_as(
        "UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+5
         WHERE binding_id=$1 RETURNING pg_backend_pid(),snapshot_revision",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&mut *other)
    .await
    .unwrap();
    let save = f.worker.dispatch_learning();
    let commit = async { other.commit().await.unwrap() };
    let (saved, ()) = crate::db::scratch::once_waiting(&f.pool, pid, save, commit).await;
    saved.unwrap();
    assert_eq!(status(&f, &c.id).await.0, "promoted");
    let at: Option<i64> = sqlx::query_scalar(
        "SELECT saved_at_snapshot FROM memory_item_versions WHERE lineage_id=$1 AND is_latest",
    )
    .bind(c.proposal.record.lineage_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(at, Some(number));
}

/// EX-295: every writer locks the project first and the proposal second. This save did it
/// the other way round, so a change of the same proposal in that moment was a deadlock, and
/// since the migration's trigger locks the project inside the save, its end was a rejected
/// proposal. Now the save waits for the project before it holds anything.
#[tokio::test]
async fn a_change_of_the_proposal_during_a_save_without_its_judge_is_no_deadlock() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    memory(&f, "semantic", "Deploy route", OLD).await;
    let c = consolidate(&f, 0.9).await;
    sqlx::query(
        "UPDATE memory_learning_queue SET expires_at=clock_timestamp()-interval '1 second'",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    let mut other = f.pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar(
        "SELECT pg_backend_pid() FROM memory_item_store_state WHERE binding_id=$1 FOR UPDATE",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&mut *other)
    .await
    .unwrap();
    let change = async {
        let changed = sqlx::query(
            "UPDATE memory_write_candidates SET revision=revision+1 WHERE binding_id=$1 AND id=$2",
        )
        .bind(f.scope.binding_id)
        .bind(&c.id)
        .execute(&mut *other)
        .await;
        // Postgres ends either side of a deadlock; both ends are wrong here.
        match changed {
            Ok(changed) => {
                other.commit().await.unwrap();
                Ok(changed.rows_affected())
            }
            Err(error) => {
                other.rollback().await.unwrap();
                Err(error.to_string())
            }
        }
    };
    let save = f.worker.dispatch_learning();
    let (saved, changed) = crate::db::scratch::once_waiting(&f.pool, pid, save, change).await;
    let rejected: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_write_reviews WHERE candidate_id=$1 AND action='rejected'",
    )
    .bind(&c.id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    let end = status(&f, &c.id).await.0;
    assert_eq!(
        (saved.is_ok(), changed, end.as_str(), rejected),
        (true, Ok(1), "promoted", 0)
    );
    assert_eq!(current_with(&f, "beta-2").await, 1);
}

/// EX-295: after a save that failed, the rejection takes the project first too. The database
/// itself says whether this transaction holds the project's row when it rejects the proposal.
#[tokio::test]
async fn a_rejection_after_a_failed_save_takes_the_project_first() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    memory(&f, "semantic", "Deploy route", OLD).await;
    let c = consolidate(&f, 0.9).await;
    sqlx::raw_sql(
        "CREATE FUNCTION test_project_first() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
            IF NEW.status<>'rejected' THEN RAISE EXCEPTION 'this save fails'; END IF;
            IF NOT EXISTS(SELECT 1 FROM memory_item_store_state s WHERE s.binding_id=NEW.binding_id
                AND s.xmax=pg_current_xact_id()::xid)
            THEN RAISE EXCEPTION 'the project is not held'; END IF;
            RETURN NEW; END $$;
         CREATE TRIGGER test_project_first BEFORE UPDATE ON memory_write_candidates
            FOR EACH ROW EXECUTE FUNCTION test_project_first();
         UPDATE memory_learning_queue SET expires_at=clock_timestamp()-interval '1 second'",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    f.worker.dispatch_learning().await.unwrap();
    assert_eq!(status(&f, &c.id).await.0, "rejected");
}

#[tokio::test]
async fn a_judge_that_never_runs_does_not_cost_the_fact() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let old = memory(&f, "semantic", "Deploy route", OLD).await;
    let c = consolidate(&f, 0.9).await;
    assert_eq!(status(&f, &c.id).await.0, "pending");
    sqlx::query(
        "UPDATE memory_learning_queue SET expires_at=clock_timestamp()-interval '1 second'",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    f.worker.dispatch_learning().await.unwrap();
    assert_eq!(status(&f, &c.id).await.0, "promoted");
    let (saved, versions) = head(&f, c.proposal.record.lineage_id).await;
    assert_eq!((saved.content.as_str(), versions), (NEW, 1));
    assert_eq!(saved.trust_tier, "derived_trusted");
    assert_eq!(head(&f, old.lineage_id).await.1, 1);
}

#[tokio::test]
async fn facts_of_one_run_are_not_compared_with_each_other() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    *f.fake.facts.lock().unwrap() = json!({"facts":[
        fact_with("Deploy route", OLD),
        fact_with("Deploy announcement", OTHER),
    ]});
    *f.fake.quality.lock().unwrap() = json!({"score":0.9,"reason":"Fixture vote."});
    f.submit(Options::default()).await;
    f.drain().await;
    // Both saved at once: no comparison was queued for the second.
    assert_eq!(current_with(&f, "alpha-1").await, 1);
    assert_eq!(current_with(&f, "release channel").await, 1);
    let queued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_consolidation_decisions WHERE reason='possible_contradiction'",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(queued, 0);
}

/// An agent's own save of `OLD`, judged live. Returns its item id and lineage.
async fn agent_memory(f: &Fixture) -> (String, Uuid) {
    *f.fake.quality.lock().unwrap() = json!({"score":0.9,"reason":"Fixture vote."});
    let reply = relay(f, OLD, false, json!({})).await.unwrap();
    judge(f).await;
    let saved = status(f, reply["candidate"]["id"].as_str().unwrap()).await;
    assert_eq!(saved.0, "promoted");
    let id = saved.2.unwrap();
    let lineage = sqlx::query_scalar("SELECT lineage_id FROM memory_item_versions WHERE id=$1")
        .bind(&id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    (id, lineage)
}

#[tokio::test]
async fn an_agent_save_that_contradicts_a_current_memory_replaces_it() {
    if skip() {
        return;
    }
    // The relayed memory's title is its text.
    let compared = |relationship: &str, score: f64| {
        json!({"score":0.0,"reason":"x","relationship":"unrelated",
            "by_target":{OLD:{"score":score,"reason":"x","relationship":relationship}}})
    };
    let f = Fixture::new().await;
    let (old, lineage) = agent_memory(&f).await;
    *f.fake.quality.lock().unwrap() = compared("contradicts", 0.9);
    let reply = relay(&f, NEW, false, json!({})).await.unwrap();
    let id = reply["candidate"]["id"].as_str().unwrap().to_string();
    judge(&f).await;
    let (state, _, result, _) = status(&f, &id).await;
    assert_eq!(state, "promoted");
    let (new, versions) = head(&f, lineage).await;
    assert_eq!(Some(new.id.as_str()), result.as_deref());
    assert_eq!((new.content.as_str(), versions), (NEW, 2));
    assert_eq!(new.predecessor_id.as_deref(), Some(old.as_str()));
    assert_eq!(current_with(&f, "alpha-1").await, 0);

    // Close wording without a contradiction: saved beside it on its own vote.
    let f = Fixture::new().await;
    let (_, lineage) = agent_memory(&f).await;
    *f.fake.quality.lock().unwrap() = json!({"score":0.9,"reason":"x","relationship":"refines"});
    let reply = relay(&f, NEW, false, json!({})).await.unwrap();
    let id = reply["candidate"]["id"].as_str().unwrap().to_string();
    judge(&f).await;
    assert_eq!(status(&f, &id).await.0, "promoted");
    assert_eq!(head(&f, lineage).await.1, 1);
    assert_eq!(current_with(&f, "alpha-1").await, 1);
    assert_eq!(current_with(&f, "beta-2").await, 1);
}

#[tokio::test]
async fn same_lesson_adds_evidence_without_another_version_or_judge_call() {
    if skip() {
        return;
    }
    let again =
        "The worker service deploys through the release pipeline using deploy.sh on host alpha-1.";
    for content in [OLD, again] {
        let f = Fixture::new().await;
        let original = memory(&f, "semantic", "Deploy route", OLD).await;
        *f.fake.facts.lock().unwrap() =
            json!({"facts":[fact_with("Worker rollout procedure", content)]});
        *f.fake.quality.lock().unwrap() = json!({"score":0.90,"reason":"same_lesson_1: Both describe the same release procedure."});
        let calls = f.fake.calls.load(Ordering::SeqCst);
        let job = f.submit(Options::default()).await;
        f.drain().await;
        assert_eq!(f.state(job).await.0, "succeeded");
        assert_eq!(f.fake.calls.load(Ordering::SeqCst) - calls, 2);
        let item = f
            .store
            .detail(&f.scope, &f.fence, &original.id)
            .await
            .unwrap();
        assert_eq!(item.sources.len(), 2);
        assert_eq!(current_with(&f, "alpha-1").await, 1);
        assert_eq!(head(&f, original.lineage_id).await.1, 1);
        let target: String = sqlx::query_scalar("SELECT target_id FROM memory_consolidation_decisions WHERE job_id=$1 AND reason='equivalent_lesson'")
            .bind(job).fetch_one(&f.pool).await.unwrap();
        assert_eq!(target, original.id);
    }
}

#[tokio::test]
async fn same_lesson_in_another_project_is_saved_separately() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let binding = Uuid::new_v4();
    let repo = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,'project','second-project')")
        .bind(binding).bind(f.scope.tenant_id).bind(repo).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode) VALUES($1,true,ARRAY[1,1,1],1,true,'learn')")
        .bind(binding).execute(&f.pool).await.unwrap();
    let mut second = f.record.clone();
    second.kind = "semantic".into();
    second.content = OLD.into();
    second.scope_id = "second-project".into();
    second.applicability = Applicability::Project {
        repository_id: repo,
    };
    second.id = format!("mem_{}", Uuid::new_v4());
    second.lineage_id = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_item_versions(tenant_id,binding_id,id,lineage_id,revision,recorded_from,created_at,is_latest,status,sensitivity,applicability_key,payload) VALUES($1,$2,$3,$4,1,now(),now(),true,'active',$5,$6,$7)")
        .bind(f.scope.tenant_id).bind(binding).bind(&second.id).bind(second.lineage_id)
        .bind(&second.sensitivity).bind(repo).bind(json!(second)).execute(&f.pool).await.unwrap();
    *f.fake.facts.lock().unwrap() = json!({"facts":[fact_with("Deploy route", OLD)]});
    // Even an answer naming a neighbour that was never offered cannot merge anything.
    *f.fake.quality.lock().unwrap() = json!({"score":0.90,"reason":"same_lesson_1: synthetic"});
    let job = f.submit(Options::default()).await;
    f.drain().await;
    assert_eq!(f.state(job).await.0, "succeeded");
    assert_eq!(current_with(&f, "alpha-1").await, 2);
}

#[tokio::test]
async fn an_agent_quality_vote_can_corroborate_a_less_similar_paraphrase() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let (old, lineage) = agent_memory(&f).await;
    let wording = "For a worker rollout, use deploy.sh from the release pipeline. Its destination is alpha-1.";
    assert!(reconcile::similarity(OLD, wording) < conflict::SIMILARITY);
    *f.fake.quality.lock().unwrap() =
        json!({"score":0.9,"reason":"same_lesson_1: Same procedure and host."});
    let reply = relay(&f, wording, false, json!({})).await.unwrap();
    judge(&f).await;
    let result = status(&f, reply["candidate"]["id"].as_str().unwrap()).await;
    assert_eq!(result.0, "merged");
    assert_eq!(result.2.as_deref(), Some(old.as_str()));
    assert_eq!(head(&f, lineage).await.1, 1);
    assert_eq!(
        f.store
            .detail(&f.scope, &f.fence, &old)
            .await
            .unwrap()
            .sources
            .len(),
        2
    );
}

#[tokio::test]
async fn two_equivalent_facts_in_one_judge_batch_share_the_first_promoted_memory() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let one = fact_with("Shipping cocoa", "Transport cacao in dry cedar crates.");
    let two = fact_with(
        "Packing cacao",
        "Keep cacao dry in cedar boxes during transit.",
    );
    *f.fake.facts.lock().unwrap() = json!({"facts":[one,two]});
    *f.fake.quality.lock().unwrap() = json!({"captured_votes":[
        {"title":one["title"],"content":one["content"],"vote":{"score":0.9,"reason":"Supported shipping procedure."}},
        {"title":two["title"],"content":two["content"],"vote":{"score":0.9,"reason":"same_lesson_1: Equivalent shipping procedure."}}
    ]});
    let job = f.submit(Options::default()).await;
    f.drain().await;
    assert_eq!(f.state(job).await.0, "succeeded");
    assert_eq!(current_with(&f, "cacao").await, 1);
    let reinforced: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_consolidation_decisions WHERE job_id=$1 AND ordinal=1 AND reason='equivalent_lesson'",
    ).bind(job).fetch_one(&f.pool).await.unwrap();
    assert_eq!(reinforced, 1);
}

// EX-214: a changed value in other words. Too far apart for the wording
// check (similarity under 0.70); the quality Judge sees the older memory among
// the possible copies and says the fact changes it.
const EXPORT_OLD: &str = "The nightly export job writes its archives to the bucket cold-archive-eu and keeps them for ninety days.";
const EXPORT_NEW: &str =
    "Nightly exports now land in bucket warm-archive-us, and their retention dropped to thirty days.";
const EXPORT_OTHER: &str =
    "The nightly export job emails a summary to the operations list after it finishes.";

/// One consolidation run that distils `content`, with this quality vote.
async fn consolidate_with(
    f: &Fixture,
    title: &str,
    content: &str,
    vote: Value,
) -> (Uuid, Candidate) {
    *f.fake.facts.lock().unwrap() = json!({"facts":[fact_with(title, content)]});
    *f.fake.quality.lock().unwrap() = vote;
    let job = f.submit(Options::default()).await;
    f.drain().await;
    let value: Value = sqlx::query_scalar(
        "SELECT payload FROM memory_write_candidates WHERE payload#>>'{proposal,record,content}'=$1",
    )
    .bind(content)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    (job, serde_json::from_value(value).unwrap())
}
async fn compared(f: &Fixture, candidate: &str) -> Option<Vec<String>> {
    let targets: Option<Value> = sqlx::query_scalar(
        "SELECT payload#>'{conflict_check,targets}' FROM memory_consolidation_decisions WHERE candidate_id=$1",
    )
    .bind(candidate)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    targets.filter(|t| !t.is_null()).map(|t| {
        t.as_array()
            .unwrap()
            .iter()
            .map(|t| t["id"].as_str().unwrap().to_string())
            .collect()
    })
}

#[test]
fn the_changed_value_pairs_are_far_apart_in_wording() {
    assert!(reconcile::similarity(EXPORT_OLD, EXPORT_NEW) < conflict::SIMILARITY);
    assert!(reconcile::similarity(EXPORT_OTHER, EXPORT_NEW) < conflict::SIMILARITY);
}

#[test]
fn only_an_offered_memory_can_be_named_as_changed() {
    let vote = |reason: &str| wire::Quality {
        same_lesson: None,
        changes_lesson: None,
        verdict: wire::Verdict::Approve,
        score: 0.9,
        reason: reason.into(),
        owner_words: None,
        rejection: None,
    };
    let memory = copies::Compared::Memory(Target {
        id: "mem_a".into(),
        revision: 3,
    });
    let earlier = copies::Compared::EarlierFact { earlier_fact: 0 };
    let offered = [memory, earlier];
    let named = copies::changed(&vote("changes_lesson_1: bucket moved"), &offered).unwrap();
    assert_eq!((named.id.as_str(), named.revision), ("mem_a", 3));
    // An earlier fact of the same vote, a place nobody was offered, a missing
    // number and the other answers name nothing.
    for reason in [
        "changes_lesson_2: x",
        "changes_lesson_3: x",
        "changes_lesson_0: x",
        "changes_lesson_: x",
        "same_lesson_1: x",
        "new_lesson: x",
        "changes_lesson_1 without a colon",
    ] {
        assert!(
            copies::changed(&vote(reason), &offered).is_none(),
            "{reason}"
        );
    }
    // A new lesson is never a same lesson, and a change is never a copy.
    assert!(copies::selected(&vote("changes_lesson_1: x"), &offered).is_none());
}

#[tokio::test]
async fn a_changed_value_in_other_words_replaces_the_older_memory_once_the_correction_judge_agrees()
{
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let old = memory(&f, "semantic", "Export archive bucket", EXPORT_OLD).await;
    let (_, c) = consolidate_with(
        &f,
        "Export bucket moved",
        EXPORT_NEW,
        json!({"score":0.9,"reason":"changes_lesson_1: The bucket and retention changed."}),
    )
    .await;
    // Not saved yet: the named memory waits for the correction judge.
    assert_eq!(status(&f, &c.id).await.0, "pending");
    assert_eq!(compared(&f, &c.id).await, Some(vec![old.id.clone()]));
    *f.fake.quality.lock().unwrap() = json!({"score":0.0,"reason":"x","relationship":"unrelated",
        "by_target":{"Export archive bucket":{"score":0.9,"reason":"x","relationship":"contradicts"}}});
    judge(&f).await;
    let (state, _, result, _) = status(&f, &c.id).await;
    assert_eq!(state, "promoted");
    // The older memory's line continues with the new value; its text stays in history.
    let (new, versions) = head(&f, old.lineage_id).await;
    assert_eq!(Some(new.id.as_str()), result.as_deref());
    assert_eq!((new.revision, versions), (2, 2));
    assert_eq!(new.predecessor_id.as_deref(), Some(old.id.as_str()));
    assert_eq!(new.content, EXPORT_NEW);
    let kept: String =
        sqlx::query_scalar("SELECT payload->>'content' FROM memory_item_versions WHERE id=$1")
            .bind(&old.id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(kept, EXPORT_OLD);
    assert_eq!(current_with(&f, "cold-archive-eu").await, 0);
    assert_eq!(current_with(&f, "warm-archive-us").await, 1);
}

#[tokio::test]
async fn two_true_facts_about_different_things_are_never_linked() {
    if skip() {
        return;
    }
    // The quality Judge says the fact is a new lesson: no comparison, no extra call.
    let f = Fixture::new().await;
    let other = memory(&f, "semantic", "Export summary mail", EXPORT_OTHER).await;
    let calls = f.fake.calls.load(Ordering::SeqCst);
    let (job, c) = consolidate_with(
        &f,
        "Export bucket",
        EXPORT_NEW,
        json!({"score":0.9,"reason":"new_lesson: Another part of the export job."}),
    )
    .await;
    assert_eq!(f.state(job).await.0, "succeeded");
    assert_eq!(f.fake.calls.load(Ordering::SeqCst) - calls, 2);
    assert_eq!(compared(&f, &c.id).await, None);
    assert_eq!(status(&f, &c.id).await.0, "promoted");
    assert_eq!(head(&f, other.lineage_id).await.1, 1);
    assert_eq!(current_with(&f, "operations list").await, 1);
    assert_eq!(current_with(&f, "warm-archive-us").await, 1);

    // A mistaken quality vote only asks for a comparison: the correction judge
    // finds the two facts unrelated, so both stay current and nothing is linked.
    let f = Fixture::new().await;
    let other = memory(&f, "semantic", "Export summary mail", EXPORT_OTHER).await;
    let (_, c) = consolidate_with(
        &f,
        "Export bucket",
        EXPORT_NEW,
        json!({"score":0.9,"reason":"changes_lesson_1: synthetic mistake"}),
    )
    .await;
    assert_eq!(compared(&f, &c.id).await, Some(vec![other.id.clone()]));
    *f.fake.quality.lock().unwrap() = json!({"score":0.0,"reason":"x","relationship":"unrelated",
        "by_target":{"Export summary mail":{"score":0.0,"reason":"x","relationship":"unrelated"}}});
    judge(&f).await;
    let (state, _, result, _) = status(&f, &c.id).await;
    assert_eq!(state, "promoted");
    assert_ne!(result.as_deref(), Some(other.id.as_str()));
    let (kept, versions) = head(&f, other.lineage_id).await;
    assert_eq!((kept.id, versions), (other.id, 1));
    assert_eq!(current_with(&f, "operations list").await, 1);
    assert_eq!(current_with(&f, "warm-archive-us").await, 1);
}

#[tokio::test]
async fn a_memory_keyed_to_an_entity_is_compared_and_its_next_version_keeps_the_key() {
    if skip() {
        return;
    }
    let f = Fixture::new().await;
    let mut record = f.record.clone();
    record.kind = "semantic".into();
    record.title = "Deploy route".into();
    record.content = OLD.into();
    record.summary = OLD.into();
    record.scope_type = f.scope.scope_type.clone();
    record.scope_id = f.scope.upstream_project_id.clone();
    record.entity_id = Some("mement_fixture_worker_service".into());
    record.entity_label = Some("Worker service".into());
    record.attribute_key = Some("deploy_route".into());
    let source = f.add(record).await;
    let c = consolidate(&f, 0.9).await;
    // Before EX-214 a keyed memory was never compared, so both stayed current.
    assert_eq!(compared(&f, &c.id).await, Some(vec![source.id.clone()]));
    *f.fake.quality.lock().unwrap() = votes("contradicts", 0.9);
    judge(&f).await;
    assert_eq!(status(&f, &c.id).await.0, "promoted");
    let (new, versions) = head(&f, source.lineage).await;
    assert_eq!(versions, 2);
    assert_eq!(new.content, NEW);
    assert_eq!(
        new.entity_id.as_deref(),
        Some("mement_fixture_worker_service")
    );
    assert_eq!(new.attribute_key.as_deref(), Some("deploy_route"));
    assert_eq!(current_with(&f, "alpha-1").await, 0);
}

/// EX-228: a correction the correction judge does not apply is still saved
/// as a new memory when the quality Judge named no reason to reject it,
/// unless the correction judge found that it contradicts the old memory.
#[tokio::test]
async fn a_declined_correction_with_no_named_reason_is_saved_beside_the_old_memory() {
    if skip() {
        return;
    }
    for (score, rejection, relationship, expected) in [
        (0.5, "", "refines", "promoted"),
        (0.4, "", "refines", "rejected"),
        (0.5, "not_supported", "refines", "rejected"),
        (0.5, "", "contradicts", "rejected"),
    ] {
        let f = Fixture::new().await;
        let old = memory(&f, "semantic", "Deploy route", OLD).await;
        *f.fake.facts.lock().unwrap() = json!({"facts":[fact_with("Deploy route moved", NEW)]});
        *f.fake.quality.lock().unwrap() = json!({"score":score,"reason":"Fixture vote.",
            "owner_words":true,"rejection":rejection});
        let job = f
            .submit(Options {
                supersedes: Some(Target {
                    id: old.id.clone(),
                    revision: 1,
                }),
                ..Options::default()
            })
            .await;
        f.drain().await;
        assert_eq!(f.state(job).await.0, "succeeded");
        let id: String = sqlx::query_scalar(
            "SELECT id FROM memory_write_candidates WHERE payload#>>'{proposal,record,content}'=$1",
        )
        .bind(NEW)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        *f.fake.quality.lock().unwrap() =
            json!({"score":0.4,"reason":"x","relationship":relationship});
        judge(&f).await;
        let (state, _, result, _) = status(&f, &id).await;
        assert_eq!(state, expected, "{rejection} {relationship}");
        // The old memory is never replaced by a declined correction.
        assert_eq!(head(&f, old.lineage_id).await.1, 1);
        assert_eq!(current_with(&f, "alpha-1").await, 1);
        if expected == "promoted" {
            assert_ne!(result.as_deref(), Some(old.id.as_str()));
            assert_eq!(current_with(&f, "beta-2").await, 1);
        }
    }
}
