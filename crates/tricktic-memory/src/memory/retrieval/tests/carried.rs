//! EX-295: what a write during a recall does to it. Every step is fixed: the
//! write happens at a named stage of the recall and is committed before the
//! recall goes on. Nothing here depends on time or load.
use super::*;
use crate::memory::store::items::Edit;
use std::sync::atomic::{AtomicUsize, Ordering};
use timing::{Stage, TEST_STAGE};

/// Memory history is immutable: every change of a memory is a new version.
async fn edit(f: &Fixture, replacement: Record) {
    f.store
        .edit(
            &f.scope,
            &f.fence,
            &f.record.id,
            Uuid::new_v4(),
            "changed-in-the-middle",
            Edit {
                expected_revision: f.record.revision,
                replacement,
                applicability_confirmation: None,
            },
        )
        .await
        .unwrap();
}

pub(super) async fn correct(f: &Fixture) {
    let mut replacement = f.record.clone();
    replacement.content = "synthetic fact, corrected in the middle".into();
    edit(f, replacement).await;
}

async fn save(f: &Fixture, id: &str, text: &str) {
    save_until(f, id, text, None).await
}

async fn save_until(f: &Fixture, id: &str, text: &str, until: Option<&str>) {
    let mut v = version(f.record.clone());
    v.record.id = id.into();
    v.record.lineage_id = Uuid::new_v4();
    v.record.title = text.into();
    v.record.summary = text.into();
    v.record.content = text.into();
    v.record.valid_until = until.map(Into::into);
    v.sources[0].id = format!("source-{id}");
    import(f, vec![v]).await.unwrap();
    if text.contains("synthetic") {
        // As the worker does later; the others share neither word nor meaning.
        sqlx::query("INSERT INTO memory_retrieval_vectors(tenant_id,item_id,item_revision,model_space,embedding) SELECT tenant_id,$2,1,model_space,embedding FROM memory_retrieval_vectors WHERE tenant_id=$1 AND item_id=$3")
            .bind(f.scope.tenant_id)
            .bind(id)
            .bind(&f.record.id)
            .execute(&f.pool)
            .await
            .unwrap();
    }
}

async fn change(f: &Fixture, what: &str) {
    match what {
        "corrected" => correct(f).await,
        "stale" => {
            f.store
                .staleness_signal(
                    &f.scope,
                    &f.fence,
                    &f.record.id,
                    &json!({"flag":"contradicted"}),
                )
                .await
                .unwrap();
        }
        "excluded" => {
            let mut replacement = f.record.clone();
            replacement.status = "archived".into();
            edit(f, replacement).await;
        }
        // A new version that ended in the past.
        "ended" => {
            let mut replacement = f.record.clone();
            replacement.valid_until = Some("2026-01-02T00:00:00Z".into());
            edit(f, replacement).await;
        }
        "feedback" => {
            let receipt_id: Uuid = sqlx::query_scalar(
                "SELECT id FROM memory_retrieval_receipts WHERE binding_id=$1 LIMIT 1",
            )
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
            crate::memory::feedback::Feedback::new(f.store.clone())
                .explicit(
                    &f.scope,
                    &f.fence,
                    "voted-in-the-middle",
                    crate::memory::feedback::Label {
                        receipt_id,
                        item_id: f.record.id.clone(),
                        expected_revision: f.record.revision,
                        signal: "negative".into(),
                        score: -1.0,
                    },
                )
                .await
                .unwrap();
        }
        // A trigger moves the number. The memory stays, a little less similar.
        "reembedded" => {
            sqlx::query("UPDATE memory_retrieval_vectors SET embedding=ARRAY[0.99,0.1]::double precision[] WHERE tenant_id=$1 AND item_id=$2")
                .bind(f.scope.tenant_id)
                .bind(&f.record.id)
                .execute(&f.pool)
                .await
                .unwrap();
        }
        // The lineage counts for the whole account, but only the number of the
        // project in which the erasure is made moves.
        "erased" | "erased_elsewhere" => {
            let made_in = if what == "erased" {
                f.scope.binding_id
            } else {
                empty_fixture().await.scope.binding_id
            };
            sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id) VALUES($1,$2,gen_random_uuid(),991,$3)")
                .bind(f.scope.tenant_id)
                .bind(made_in)
                .bind(f.record.lineage_id)
                .execute(&f.pool)
                .await
                .unwrap();
        }
        "revoked" => {
            sqlx::query("UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE id=$1")
                .bind(f.grant)
                .execute(&f.pool)
                .await
                .unwrap();
        }
        // No write touches the memory. The save only moves the number.
        "time runs out" => {
            timing::test_clock::NOW.with(|now| *now.lock().unwrap() = TOO_LATE);
            save(f, "mem_unrelated", "harbour kiln").await
        }
        "unrelated" => save(f, "mem_unrelated", "harbour kiln").await,
        "unrelated_again" => save(f, "mem_unrelated_2", "harbour kiln").await,
        "matching" => save(f, "mem_matching", "synthetic harbour").await,
        "correction" => save(f, "mem_new", CORRECTION).await,
        "correction_again" => save(f, "mem_newer", CORRECTION).await,
        "decision" => save(f, "mem_new", DECISION).await,
        _ => unreachable!(),
    }
}

const OLD: &str = "synthetic Northwind backups are retained for thirty days";
const CORRECTION: &str = "Correction: synthetic Northwind backups are retained for seven days";
const DECISION: &str =
    "Superseding owner decision: synthetic Northwind backups are retained for seven days";

/// One recall during which `what` happens once, at `at`. Returns the reply and
/// how often the recall searched.
async fn during(f: &Arc<Fixture>, at: Stage, what: &'static str) -> (Result<Value>, usize) {
    while_running(f, at, vec![what], false).await
}

/// One recall. Each time it comes by `at`, the next one of `whats` happens. With
/// `hook` it is the lookup of a task start instead of an asked one.
async fn while_running(
    f: &Arc<Fixture>,
    at: Stage,
    whats: Vec<&'static str>,
    hook: bool,
) -> (Result<Value>, usize) {
    let searches = Arc::new(AtomicUsize::new(0));
    let (writer, counted, whats) = (f.clone(), searches.clone(), Arc::new(whats));
    let done = Arc::new(AtomicUsize::new(0));
    let step = Arc::new(move |stage| {
        let (f, counted, done) = (writer.clone(), counted.clone(), done.clone());
        let whats = whats.clone();
        Box::pin(async move {
            if stage == Stage::CandidateSql {
                counted.fetch_add(1, Ordering::SeqCst);
            }
            if stage == at {
                if let Some(what) = whats.get(done.fetch_add(1, Ordering::SeqCst)) {
                    change(&f, what).await;
                }
            }
        }) as std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
    });
    let _clock = timing::test_clock::pause().await;
    let result = TEST_STAGE
        .scope(step, f.retrieval.recall(&f.scope, &f.fence, query(), hook))
        .await;
    tokio::time::resume();
    (result, searches.load(Ordering::SeqCst))
}

async fn number(f: &Fixture) -> i64 {
    sqlx::query_scalar("SELECT snapshot_revision FROM memory_item_store_state WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}

async fn project() -> Arc<Fixture> {
    let mut f = fixture().await;
    f.scope.capabilities.push("memory.mark_useful".into());
    sqlx::query("UPDATE memory_facade_grants SET capabilities=$2 WHERE id=$1")
        .bind(f.grant)
        .bind(&f.scope.capabilities)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs = vec![2, 1, 1];
    races::provider(&mut f, false, false).await;
    save(&f, "mem_second", "synthetic second").await;
    Arc::new(f)
}

const POINTS: [Stage; 2] = [Stage::CandidateReadmission, Stage::PostRerankAuthorization];

#[tokio::test]
async fn an_unrelated_save_repeats_nothing_and_the_next_recall_sees_everything() {
    for at in POINTS {
        let f = project().await;
        let (reply, searches) = during(&f, at, "unrelated").await;
        let reply = reply.unwrap();
        assert_eq!(searches, 1);
        assert_eq!(reply["cache_hit"], false);
        let ids = reply["memory_item_ids"].as_array().unwrap();
        assert_eq!(ids.len(), 2, "{ids:?}");
        // It was selected before the save, so it must not answer for later.
        let next = f
            .retrieval
            .recall(&f.scope, &f.fence, query(), false)
            .await
            .unwrap();
        assert_eq!(next["cache_hit"], false);
        // A save confirmed before a recall begins is always seen, also when
        // the answer before it is cached or was carried over.
        save(&f, "mem_confirmed", "synthetic confirmed").await;
        let (seen, _) = during(&f, at, "unrelated_again").await;
        assert!(seen.unwrap()["memory_item_ids"]
            .as_array()
            .unwrap()
            .contains(&json!("mem_confirmed")));
    }
}

#[tokio::test]
async fn a_change_of_a_candidate_is_noticed_wherever_it_comes() {
    for at in POINTS {
        for what in [
            "corrected",
            "stale",
            "excluded",
            "ended",
            "feedback",
            "reembedded",
        ] {
            let f = project().await;
            if what == "feedback" {
                // A vote needs an earlier recall; the save ends its cache entry.
                f.retrieval
                    .recall(&f.scope, &f.fence, query(), false)
                    .await
                    .unwrap();
                save(&f, "mem_between", "harbour crane").await;
            }
            let (reply, searches) = during(&f, at, what).await;
            assert_eq!(searches, 2, "{what}: searched again");
            let reply = reply.unwrap();
            let old = reply["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["id"] == f.record.id.as_str() && i["revision"] == f.record.revision);
            // Flags and votes change a memory's place, not its version.
            assert!(
                matches!(what, "stale" | "feedback" | "reembedded") || !old,
                "{what}: {}",
                reply["items"]
            );
        }
        for what in ["erased", "erased_elsewhere"] {
            let f = project().await;
            if what == "erased_elsewhere" {
                // Losing a vector would move this project's number after all.
                sqlx::query(
                    "DELETE FROM memory_retrieval_vectors WHERE tenant_id=$1 AND item_id=$2",
                )
                .bind(f.scope.tenant_id)
                .bind(&f.record.id)
                .execute(&f.pool)
                .await
                .unwrap();
            }
            let before = number(&f).await;
            let (reply, _) = during(&f, at, what).await;
            assert_eq!(number(&f).await == before, what == "erased_elsewhere");
            // Searching again without it or refusing: both are right.
            if let Ok(reply) = reply {
                assert!(
                    !reply.to_string().contains(f.record.id.as_str()),
                    "{what}: {reply}"
                );
            }
        }
        let f = project().await;
        // A search holds the right it uses until it ends, so nobody can revoke
        // it in between: the earlier point is right before the search.
        let free = if at == Stage::CandidateReadmission {
            Stage::Readmission
        } else {
            at
        };
        assert!(during(&f, free, "revoked").await.0.is_err());
    }
}

const IN_TIME: OffsetDateTime = time::macros::datetime!(2026-06-01 12:00 UTC);
const TOO_LATE: OffsetDateTime = time::macros::datetime!(2026-06-01 13:00 UTC);

/// The memory itself says until when it holds. It is found before that moment, and
/// the moment passes during the recall. Only the test's own clock moves.
#[tokio::test]
async fn a_memory_whose_time_runs_out_in_the_middle_is_not_delivered() {
    for at in POINTS {
        for what in ["unrelated", "time runs out"] {
            let f = project().await;
            let until = Some("2026-06-01T12:30:00Z");
            save_until(&f, "mem_brief", "synthetic brief", until).await;
            let now = Arc::new(std::sync::Mutex::new(IN_TIME));
            let (reply, searches) = timing::test_clock::NOW
                .scope(now, during(&f, at, what))
                .await;
            let reply = reply.unwrap();
            assert_eq!(delivered(&reply, "mem_brief"), what == "unrelated");
            assert!(delivered(&reply, &f.record.id));
            assert_eq!(searches, if what == "unrelated" { 1 } else { 2 });
        }
    }
}

fn delivered(reply: &Value, id: &str) -> bool {
    reply["memory_item_ids"]
        .as_array()
        .unwrap()
        .contains(&json!(id))
}

#[tokio::test]
async fn a_new_matching_memory_is_left_to_the_next_recall() {
    for hook in [false, true] {
        for at in POINTS {
            let f = project().await;
            let before = number(&f).await;
            let (reply, searches) = while_running(&f, at, vec!["matching"], hook).await;
            let reply = reply.unwrap();
            assert_eq!(searches, 1);
            assert!(!delivered(&reply, "mem_matching"));
            // The reply and its receipt name the number under which everything
            // in them was read, and beside it the older one of the search.
            let after = number(&f).await;
            assert!(after > before);
            assert_eq!(reply["snapshot"]["source_revision"], after);
            assert_eq!(reply["committed_source_revision"], after);
            assert_eq!(reply["searched_source_revision"], before);
            let (read, searched): (i64, Option<i64>) = sqlx::query_as(
                "SELECT source_revision,(snapshot->>'searched_source_revision')::bigint
                 FROM memory_retrieval_receipts WHERE id=$1",
            )
            .bind(Uuid::parse_str(reply["recall_id"].as_str().unwrap()).unwrap())
            .fetch_one(&f.pool)
            .await
            .unwrap();
            assert_eq!((read, searched), (after, Some(before)));

            let next = f
                .retrieval
                .recall(&f.scope, &f.fence, query(), hook)
                .await
                .unwrap();
            assert_eq!(next["cache_hit"], false);
            assert!(delivered(&next, "mem_matching"), "hook {hook}: {next}");
            assert!(next.get("searched_source_revision").is_none());
        }
    }
}

#[tokio::test]
async fn a_new_explicit_correction_searches_again_and_withholds_the_old_fact() {
    for hook in [false, true] {
        for at in POINTS {
            for what in ["correction", "decision"] {
                let f = project().await;
                save(&f, "mem_old", OLD).await;
                let (reply, searches) = while_running(&f, at, vec![what], hook).await;
                let reply = reply.unwrap();
                assert_eq!(searches, 2, "{what}");
                assert!(!delivered(&reply, "mem_old"), "{what}: {reply}");
                assert!(delivered(&reply, "mem_new"), "{what}: {reply}");
                assert!(reply.get("searched_source_revision").is_none());
            }
        }
        // Without a correction the old fact is delivered, and one that was
        // confirmed before the recall began counts at once.
        let f = project().await;
        save(&f, "mem_old", OLD).await;
        let (reply, searches) = while_running(&f, POINTS[0], vec!["unrelated"], hook).await;
        assert!(delivered(&reply.unwrap(), "mem_old"));
        assert_eq!(searches, 1);
        change(&f, "correction").await;
        let (reply, searches) = while_running(&f, POINTS[0], vec!["unrelated_again"], hook).await;
        assert!(!delivered(&reply.unwrap(), "mem_old"));
        assert_eq!(searches, 1);
    }
}

#[tokio::test]
async fn a_second_correction_ends_the_recall_instead_of_delivering_the_old_fact() {
    for hook in [false, true] {
        let f = project().await;
        save(&f, "mem_old", OLD).await;
        let (reply, _) =
            while_running(&f, POINTS[1], vec!["correction", "correction_again"], hook).await;
        assert_eq!(reply.unwrap_err(), Error::Conflict);
    }
}

/// Rows and index entries, and blocks, that this transaction has read so far from the
/// memory's own tables. Unlike EXPLAIN this sees the plan a prepared statement used.
async fn read_so_far(a: &mut Access) -> (i64, i64) {
    sqlx::query_as(
        "SELECT sum(pg_stat_get_xact_tuples_returned(oid))::bigint,
           sum(pg_stat_get_xact_blocks_fetched(oid))::bigint FROM pg_class
         WHERE relkind IN ('r','i','t') AND relnamespace<>'pg_catalog'::regnamespace",
    )
    .fetch_one(&mut *a.tx)
    .await
    .unwrap()
}

/// Both questions after a moved number cost what they ask for, not what the project
/// holds, also with the one plan for all projects that PostgreSQL may keep after five
/// runs on a connection. They run while every save of the project waits.
#[tokio::test]
async fn looking_again_does_not_read_the_project() {
    let (pool, _scratch) = crate::db::scratch::ScratchDatabase::migrated("newer").await;
    let f = empty_fixture_with_pool(pool).await;
    let space = races::space();
    let mut counts = vec![];
    for page in 0..10 {
        let items = (0..200)
            .map(|n| {
                let mut v = version(f.record.clone());
                v.record.id = format!("mem_{page}_{n:03}");
                v.record.lineage_id = Uuid::new_v4();
                v.record.title = format!("Synthetic fact {page} {n} EX-86");
                v.sources[0].id = format!("source-{page}-{n}");
                v
            })
            .collect();
        import(&f, items).await.unwrap();
        if page != 0 && page != 9 {
            continue;
        }
        sqlx::query("INSERT INTO memory_retrieval_vectors(tenant_id,item_id,item_revision,model_space,embedding) SELECT tenant_id,id,revision,$2,ARRAY[0.6,0.8]::double precision[] FROM memory_item_versions WHERE binding_id=$1 ON CONFLICT DO NOTHING")
            .bind(f.scope.binding_id)
            .bind(json!(space))
            .execute(&f.pool)
            .await
            .unwrap();
        for table in [
            "memory_item_versions",
            "memory_search_documents",
            "memory_retrieval_vectors",
        ] {
            sqlx::raw_sql(&format!("VACUUM ANALYZE {table}"))
                .execute(&f.pool)
                .await
                .unwrap();
        }
        let vector = provider::Embedding {
            space: space.clone(),
            vector: vec![1.0, 0.0],
        };
        // An identifier in the question takes the longest way through the query.
        let q = Recall {
            query: "synthetic EX-86".into(),
            ..query()
        };
        let mut a = f.retrieval.gate(&f.scope, &f.fence).await.unwrap();
        let searched = a.snapshot;
        let mut records = f
            .retrieval
            .candidates(&mut a, &q, Some(&vector))
            .await
            .unwrap();
        a.commit().await.unwrap();
        records.truncate(100);
        assert_eq!(records.len(), 100);
        let basis = store::Basis {
            snapshot: searched,
            searched,
            vector: Some(vector),
            ranked: None,
        };
        // One memory is newer than the search.
        save(&f, &format!("mem_newer_{page}"), "harbour EX-86").await;
        let mut a = f.retrieval.gate(&f.scope, &f.fence).await.unwrap();
        // What a connection may have come to on its own.
        sqlx::query("SET LOCAL plan_cache_mode=force_generic_plan")
            .execute(&mut *a.tx)
            .await
            .unwrap();
        let start = read_so_far(&mut a).await;
        assert!(store::unchanged(&mut a, &q, &records, &basis)
            .await
            .unwrap());
        let named = read_so_far(&mut a).await;
        assert!(!store::corrected(&mut a, &q, &records, &basis)
            .await
            .unwrap());
        let newer = read_so_far(&mut a).await;
        counts.push([
            (named.0 - start.0, named.1 - start.1),
            (newer.0 - named.0, newer.1 - named.1),
        ]);
        a.tx.rollback().await.unwrap();
    }
    eprintln!("rows and blocks for named and new memories, 200 and 2000: {counts:?}");
    // Ten times as many memories: the same rows. Deeper indexes cost some blocks more,
    // one for each lookup, and the named memories take many lookups.
    for ((few, many), blocks) in counts[0].iter().zip(&counts[1]).zip([600, 20]) {
        assert!(many.0 <= few.0 + 20, "{counts:?}");
        assert!(many.1 <= few.1 + blocks, "{counts:?}");
    }
}
