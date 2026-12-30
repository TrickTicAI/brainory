//! EX-309: a lookup in the owner's global memory next to a save in a project.
use super::*;
use crate::{
    db::{scratch::ScratchDatabase, PgPool},
    memory::{
        retrieval::{
            repository::{hold_sources, task::TaskPassages, Source},
            tests::events::leg,
        },
        store::items::validate_secondary_learning,
    },
};
use serde_json::json;
use std::{future::Future, time::Duration};

const STATE: &str = "memory_item_store_state";

/// A project whose documents a global lookup may show, and that global memory.
async fn project_and_global() -> (Fixture, Scope, ScratchDatabase) {
    let (pool, scratch) = ScratchDatabase::migrated("lockorder").await;
    let mut f = empty_fixture_with_pool(pool).await;
    f.scope.upstream_project_id = "tricktic-crm".into();
    f.scope.capabilities.push("remember".into());
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs = vec![2, 1, 1];
    sqlx::query("UPDATE memory_facade_bindings SET upstream_project_id=$2 WHERE id=$1")
        .bind(f.scope.binding_id)
        .bind(&f.scope.upstream_project_id)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_facade_grants SET capabilities=$2 WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .bind(&f.scope.capabilities)
        .execute(&f.pool)
        .await
        .unwrap();
    let global = leg(&f, true, f.scope.actor_id).await;
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[2,1,1]")
        .execute(&f.pool)
        .await
        .unwrap();
    (f, global, scratch)
}

fn passages() -> Vec<Value> {
    vec![json!({"repo":"tricktic-crm","line":"synthetic"})]
}
fn source(f: &Fixture) -> Source {
    Source {
        repo: "tricktic-crm".into(),
        binding: f.scope.binding_id,
    }
}
fn found(f: &Fixture) -> TaskPassages {
    TaskPassages {
        rows: passages(),
        sources: vec![source(f)],
    }
}
/// Whether another session could change this row right now.
async fn is_free(pool: &PgPool, table: &str, key: &str, binding: Uuid) -> bool {
    let sql = format!("SELECT 1 FROM {table} WHERE {key}=$1 FOR UPDATE NOWAIT");
    match sqlx::query(&sql).bind(binding).execute(pool).await {
        Ok(_) => true,
        Err(e) => {
            let code = e.as_database_error().and_then(|e| e.code());
            assert_eq!(code.as_deref(), Some("55P03"), "{e}");
            false
        }
    }
}

/// The save holds its project and then asks for the global memory: a graded or
/// owner-wide memory is written that way. The lookup holds the global memory.
/// It used to wait for the project then, and PostgreSQL ended one of the two.
/// The save may end in a pause, so without its end the passages are left out.
#[tokio::test]
async fn a_global_lookup_and_a_project_save_do_not_deadlock() {
    let (f, global, _scratch) = project_and_global().await;
    for asked in [false, true] {
        let mut save = f
            .store
            .access(&f.scope, &f.fence, "remember", true)
            .await
            .unwrap();
        let retrieval = f.retrieval.clone();
        let (scope, fence, task) = (global.clone(), f.fence.clone(), found(&f));
        let mut lookup = tokio::spawn(async move {
            if asked {
                let mut reply = json!({});
                let read = |_| async { Some(passages()) };
                retrieval
                    .attach_read(&scope, &fence, &mut reply, read)
                    .await
                    .map(|()| reply["repo_passages"].clone())
            } else {
                let rows = retrieval.admit_task_passages(&scope, &fence, task);
                Ok(json!(rows.await))
            }
        });
        // Until the lookup is done, or holds the global memory and waits.
        let mut early = None;
        while early.is_none() {
            let waiting: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock')")
                .fetch_one(&f.pool).await.unwrap();
            if waiting {
                break;
            }
            early = tokio::time::timeout(Duration::from_millis(10), &mut lookup)
                .await
                .ok();
        }
        let saved = validate_secondary_learning(&mut save.tx, &global, &f.fence, true).await;
        let ended = save.commit().await;
        let shown = match early {
            Some(done) => done.unwrap(),
            None => lookup.await.unwrap(),
        };
        assert_eq!((saved, ended, shown), (Ok(()), Ok(()), Ok(json!([]))));
    }
}

/// An ordinary save is over in a moment. The lookup asks again, and while it
/// waits it holds nothing that the save may want.
#[tokio::test]
async fn passages_are_delivered_once_the_save_is_over() {
    let (f, global, _scratch) = project_and_global().await;
    let save = f
        .store
        .access(&f.scope, &f.fence, "remember", true)
        .await
        .unwrap();
    let mut save = Some(save);
    let mut tries = 0;
    let sources = [source(&f)];
    let wait = |n: usize| {
        tries = n + 1;
        let save = save.take();
        let (pool, global, fence) = (&f.pool, &global, &f.fence);
        async move {
            assert!(is_free(pool, STATE, "binding_id", global.binding_id).await);
            let mut save = save.expect("the lookup asked a third time");
            validate_secondary_learning(&mut save.tx, global, fence, true)
                .await
                .unwrap();
            save.commit().await.unwrap();
        }
    };
    let shown = f
        .retrieval
        .admitted_between(&global, &f.fence, passages(), &sources, 3, wait)
        .await;
    assert_eq!((shown, tries), (Ok(passages()), 1));
}

/// EX-309 review: the owner's pause is written but not committed when the
/// lookup asks. The answer used to be "allowed", and the text was delivered
/// after the pause had been committed.
#[tokio::test]
async fn a_pause_about_to_be_saved_holds_the_passages_back() {
    let (f, global, _scratch) = project_and_global().await;
    let binding = f.scope.binding_id;
    for change in [
        "UPDATE memory_item_store_state SET paused=true,policy_epochs[1]=policy_epochs[1]+1 WHERE binding_id=$1",
        "UPDATE memory_facade_bindings SET revoked_at=now() WHERE id=$1",
    ] {
        let mut writer = f.pool.begin().await.unwrap();
        sqlx::query(change).bind(binding).execute(&mut *writer).await.unwrap();
        let shown = f
            .retrieval
            .admit_task_passages(&global, &f.fence, found(&f))
            .await;
        writer.rollback().await.unwrap();
        assert_eq!(shown, Some(vec![]), "{change}");
    }
    // The pause is committed between two tries: that is an answer, not a wait.
    let mut writer = f.pool.begin().await.unwrap();
    sqlx::query("UPDATE memory_item_store_state SET paused=true,policy_epochs[1]=policy_epochs[1]+1 WHERE binding_id=$1")
        .bind(binding)
        .execute(&mut *writer)
        .await
        .unwrap();
    let mut writer = Some(writer);
    let sources = [source(&f)];
    let wait = |_| {
        let writer = writer.take().expect("the lookup asked a third time");
        async move { writer.commit().await.unwrap() }
    };
    let shown = f
        .retrieval
        .admitted_between(&global, &f.fence, passages(), &sources, 3, wait)
        .await;
    assert_eq!(shown, Ok(vec![]));
}

/// Until the check is committed, no pause can be saved in between. Projects
/// that are not in the answer stay free.
#[tokio::test]
async fn the_last_check_holds_the_projects_of_the_answer() {
    let (f, global, _scratch) = project_and_global().await;
    let other = leg(&f, false, f.scope.actor_id).await.binding_id;
    let project = f.scope.binding_id;
    let mut a = f.retrieval.gate(&global, &f.fence).await.unwrap();
    let held = hold_sources(&mut a, &global, &[project]).await.unwrap();
    assert_eq!(held, (vec![project], 0));
    for (binding, free) in [(project, false), (other, true)] {
        assert_eq!(is_free(&f.pool, STATE, "binding_id", binding).await, free);
        let table = "memory_facade_bindings";
        assert_eq!(is_free(&f.pool, table, "id", binding).await, free);
    }
    a.commit().await.unwrap();
    assert!(is_free(&f.pool, STATE, "binding_id", project).await);
    // A project that somebody is changing is counted, not waited for.
    let mut writer = f.pool.begin().await.unwrap();
    sqlx::query("UPDATE memory_item_store_state SET paused=true,policy_epochs[1]=policy_epochs[1]+1 WHERE binding_id=$1")
        .bind(project)
        .execute(&mut *writer)
        .await
        .unwrap();
    let mut a = f.retrieval.gate(&global, &f.fence).await.unwrap();
    let held = hold_sources(&mut a, &global, &[project]).await.unwrap();
    assert_eq!(held, (vec![], 1));
}

/// A pause counts from the moment it is saved.
#[tokio::test]
async fn passages_of_a_paused_or_revoked_project_are_not_delivered() {
    let (f, global, _scratch) = project_and_global().await;
    let shown = || {
        f.retrieval
            .admit_task_passages(&global, &f.fence, found(&f))
    };
    assert_eq!(shown().await, Some(passages()));
    let change = |set: &'static str, binding: Uuid| {
        let sql = format!("UPDATE memory_item_store_state SET {set},policy_epochs[1]=policy_epochs[1]+1 WHERE binding_id=$1");
        let pool = f.pool.clone();
        async move {
            sqlx::query(&sql)
                .bind(binding)
                .execute(&pool)
                .await
                .unwrap()
        }
    };
    for (stop, go) in [
        ("paused=true", "paused=false"),
        ("mode='off'", "mode='learn'"),
        ("restore_ready=false", "restore_ready=true"),
    ] {
        change(stop, f.scope.binding_id).await;
        assert_eq!(shown().await, Some(vec![]), "{stop}");
        change(go, f.scope.binding_id).await;
        assert_eq!(shown().await, Some(passages()), "{go}");
    }
    sqlx::query("UPDATE memory_facade_bindings SET revoked_at=now() WHERE id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(shown().await, Some(vec![]));
    // The reader's own pause refuses the whole answer.
    change("paused=true", global.binding_id).await;
    assert_eq!(shown().await, None);
}

/// The change is saved while the lookup reads the library file: after the
/// lookup asked which projects it may show, and before it delivers.
#[tokio::test]
async fn a_change_during_the_library_read_counts() {
    const PROJECT: &str = "UPDATE memory_item_store_state SET {},policy_epochs[1]=policy_epochs[1]+1 WHERE binding_id=$1";
    let set = |change| PROJECT.replace("{}", change);
    let revoke = "UPDATE memory_facade_bindings SET revoked_at=now() WHERE id=$1";
    let erase = "UPDATE memory_item_store_state SET deletion_watermark=deletion_watermark+1 WHERE binding_id=$1";
    let nothing = "SELECT $1::uuid";
    // The change, whether it is the reader's own memory, whether the library
    // can be read, and what is delivered: passages, or a refusal of it all.
    for (change, own, readable, delivered) in [
        (nothing.to_owned(), false, true, Ok(Some(1))),
        (nothing.to_owned(), false, false, Ok(None)),
        (set("paused=true"), false, true, Ok(Some(0))),
        (set("mode='off'"), false, true, Ok(Some(0))),
        (set("restore_ready=false"), false, true, Ok(Some(0))),
        (revoke.to_owned(), false, true, Ok(Some(0))),
        (set("paused=true"), true, true, Err(Error::Conflict)),
        (set("paused=true"), true, false, Err(Error::Conflict)),
        (revoke.to_owned(), true, false, Err(Error::NotFound)),
        (erase.to_owned(), true, true, Err(Error::Conflict)),
        (erase.to_owned(), true, false, Err(Error::Conflict)),
    ] {
        let (f, global, _scratch) = project_and_global().await;
        let binding = if own { &global } else { &f.scope }.binding_id;
        let shown = attached(&f, &global, readable, async {
            sqlx::query(&change)
                .bind(binding)
                .execute(&f.pool)
                .await
                .unwrap();
        })
        .await;
        assert_eq!(shown, delivered, "{change} own={own} readable={readable}");
    }
}

/// The new project may be somebody else's work under an old name. What was read
/// for the closed one is not its text.
#[tokio::test]
async fn a_project_registered_again_under_its_name_does_not_pass() {
    let (f, global, _scratch) = project_and_global().await;
    let again = async {
        sqlx::query("UPDATE memory_facade_bindings SET revoked_at=now() WHERE id=$1")
            .bind(f.scope.binding_id)
            .execute(&f.pool)
            .await
            .unwrap();
        let new = leg(&f, false, f.scope.actor_id).await;
        sqlx::query("UPDATE memory_facade_bindings SET upstream_project_id=$2 WHERE id=$1")
            .bind(new.binding_id)
            .bind(&f.scope.upstream_project_id)
            .execute(&f.pool)
            .await
            .unwrap();
    };
    assert_eq!(attached(&f, &global, true, again).await, Ok(Some(0)));
    // The next lookup reads for the new project.
    let shown = attached(&f, &global, true, async {}).await;
    assert_eq!(shown, Ok(Some(1)));
}

/// How many passages a lookup delivers when this happens while it reads.
async fn attached(
    f: &Fixture,
    global: &Scope,
    readable: bool,
    meanwhile: impl Future<Output = ()>,
) -> Result<Option<usize>> {
    let mut reply = json!({});
    let read = |permitted: Vec<String>| async move {
        assert_eq!(permitted, ["tricktic-crm"]);
        meanwhile.await;
        readable.then(passages)
    };
    f.retrieval
        .attach_read(global, &f.fence, &mut reply, read)
        .await?;
    assert_eq!(reply["repo_status"] == "unavailable", !readable);
    Ok(reply["repo_passages"].as_array().map(Vec::len))
}
