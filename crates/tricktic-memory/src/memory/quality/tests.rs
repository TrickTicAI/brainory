//! EX-309: the quality figures at the size of a large account, and alarms that
//! do not depend on them.
use super::*;
use crate::{
    db::{scratch::ScratchDatabase, PgPool},
    memory::{retrieval::tests::empty_fixture_with_pool, service::alarms_due_at},
};
use std::time::Duration;

fn at(text: &str) -> OffsetDateTime {
    OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339).unwrap()
}

/// An account with this many lookups in 28 days. See `scale.sql`.
async fn account(lookups: u32) -> (PgPool, ScratchDatabase) {
    let (pool, scratch) = ScratchDatabase::migrated("quality").await;
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('mem309.events',$1,true),set_config('mem309.now','2026-12-28T17:15:00Z',true)")
        .bind(lookups.to_string()).execute(&mut *tx).await.unwrap();
    sqlx::raw_sql(include_str!("tests/scale.sql"))
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    sqlx::query("ANALYZE").execute(&pool).await.unwrap();
    (pool, scratch)
}

async fn bindings(pool: &PgPool) -> Vec<Uuid> {
    sqlx::query_scalar(
        "SELECT id FROM memory_facade_bindings ORDER BY length(upstream_project_id),upstream_project_id",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

/// `inputs_before.sql` is the query as it was before EX-309, kept only here.
#[tokio::test]
async fn the_faster_quality_query_returns_the_same_figures() {
    let (pool, _scratch) = account(6000).await;
    let mut missing = vec![
        "/sessions",
        "/judged_7d/judged",
        "/judged_7d/cant_tell",
        "/injection_7d/negative",
        "/injection_7d/unknown_receipts",
        "/injection_7d/missing_session_items",
        "/live_quality/daily/automatic/skipped",
        "/live_quality/daily/deliberate_use/sessions_with_deliberate_use",
    ];
    for binding in bindings(&pool).await {
        for (from, to) in [
            ("2026-12-28T00:00:00Z", "2026-12-28T17:15:00Z"),
            ("2026-12-26T00:00:00Z", "2026-12-27T00:00:00Z"),
        ] {
            let mut tx = pool.begin().await.unwrap();
            let after = Quality::read_inputs(&mut tx, binding, at(from), at(to))
                .await
                .unwrap();
            let before: Value = sqlx::query_scalar(include_str!("tests/inputs_before.sql"))
                .bind(binding)
                .bind(at(from))
                .bind(at(to))
                .fetch_one(&mut *tx)
                .await
                .unwrap();
            assert_eq!(after, before, "{binding} {to}");
            // The comparison means nothing for a figure without evidence.
            missing.retain(|path| before.pointer(path).unwrap().as_i64().unwrap() == 0);
        }
    }
    assert_eq!(missing, [""; 0], "no memory has these figures");
}

/// Compiling the query took most of its time limit. Thresholds of zero ask for
/// it at any size, so this does not depend on how fast the host is.
#[tokio::test]
async fn the_quality_query_is_never_compiled() {
    let (pool, scratch) = account(200).await;
    let binding = bindings(&pool).await[1];
    // One connection, so that the next user of it is known.
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(scratch.url())
        .await
        .unwrap();
    for setting in [
        "SET jit=on",
        "SET jit_above_cost=0",
        "SET jit_inline_above_cost=0",
        "SET jit_optimize_above_cost=0",
    ] {
        sqlx::query(setting).execute(&pool).await.unwrap();
    }
    let mut tx = pool.begin().await.unwrap();
    let (from, to) = (at("2026-12-28T00:00:00Z"), at("2026-12-28T17:15:00Z"));
    Quality::read_inputs(&mut tx, binding, from, to)
        .await
        .unwrap();
    let plan: Value = sqlx::query_scalar(concat!(
        "EXPLAIN (ANALYZE,FORMAT JSON) ",
        include_str!("inputs.sql")
    ))
    .bind(binding)
    .bind(from)
    .bind(to)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert!(plan[0].get("JIT").is_none(), "{}", plan[0]["JIT"]);
    tx.commit().await.unwrap();
    let after: String = sqlx::query_scalar("SHOW jit")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(after, "on", "the setting outlived its transaction");
}

/// The opt-in measurement behind docs/ops/provider-alarm.md.
#[tokio::test]
#[ignore = "EX-309 timing at live size; about a minute"]
async fn mem309_quality_query_at_live_size() {
    let (pool, _scratch) = account(60000).await;
    let project = bindings(&pool).await[1];
    let (from, to) = (at("2026-12-28T00:00:00Z"), at("2026-12-28T17:15:00Z"));
    let mut tx = pool.begin().await.unwrap();
    for round in 0..3 {
        sqlx::query("SET LOCAL jit=on")
            .execute(&mut *tx)
            .await
            .unwrap();
        let started = std::time::Instant::now();
        let before: Value = sqlx::query_scalar(include_str!("tests/inputs_before.sql"))
            .bind(project)
            .bind(from)
            .bind(to)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let old = started.elapsed();
        let started = std::time::Instant::now();
        let after = Quality::read_inputs(&mut tx, project, from, to)
            .await
            .unwrap();
        eprintln!(
            "EX-309 round {round}: before {old:?}, after {:?}",
            started.elapsed()
        );
        assert_eq!(after, before);
    }
}

async fn waits_for_a_lock(pool: &PgPool) {
    for _ in 0..3000 {
        let waiting: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock')")
            .fetch_one(pool).await.unwrap();
        if waiting {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no session waited for a lock");
}

async fn alarm_is_active(pool: &PgPool, binding: Uuid, code: &str) -> Option<bool> {
    sqlx::query_scalar("SELECT active FROM memory_quality_alarms WHERE binding_id=$1 AND code=$2")
        .bind(binding)
        .bind(code)
        .fetch_optional(pool)
        .await
        .unwrap()
}

/// Of all the rules, only the quality query reads this table.
const ONLY_THE_QUALITY_QUERY: &str =
    "LOCK TABLE memory_maintenance_evidence IN ACCESS EXCLUSIVE MODE";

/// A save waits at most one second for the row that a sweep used to hold while
/// the quality query ran, up to its limit of five.
#[tokio::test]
async fn saves_do_not_wait_while_the_alarm_rules_are_read() {
    let (pool, _scratch) = ScratchDatabase::migrated("quality").await;
    let f = empty_fixture_with_pool(pool.clone()).await;
    let mut hold = pool.begin().await.unwrap();
    sqlx::query(ONLY_THE_QUALITY_QUERY)
        .execute(&mut *hold)
        .await
        .unwrap();
    let quality = Quality::new(f.store.clone());
    let (all, ()) = tokio::join!(
        quality.refresh_alarms(&f.scope, &f.fence, OffsetDateTime::now_utc()),
        async {
            waits_for_a_lock(&pool).await;
            let save = sqlx::query(
                "SELECT 1 FROM memory_item_store_state WHERE binding_id=$1 FOR UPDATE NOWAIT",
            )
            .bind(f.scope.binding_id)
            .execute(&pool)
            .await;
            hold.rollback().await.unwrap();
            save.expect("a save waits for the alarm rules");
        }
    );
    assert!(all.unwrap());
}

/// Two sweeps can overlap. The one that began earlier leaves an alarm alone that
/// the other has changed since, and says that it is to be asked again.
#[tokio::test]
async fn a_sweep_that_leaves_an_alarm_to_another_one_is_not_complete() {
    let (pool, _scratch) = ScratchDatabase::migrated("quality").await;
    let f = empty_fixture_with_pool(pool.clone()).await;
    let binding = f.scope.binding_id;
    let mut hold = pool.begin().await.unwrap();
    sqlx::query(ONLY_THE_QUALITY_QUERY)
        .execute(&mut *hold)
        .await
        .unwrap();
    let quality = Quality::new(f.store.clone());
    let sweep = || quality.refresh_alarms(&f.scope, &f.fence, OffsetDateTime::now_utc());
    let (all, ()) = tokio::join!(sweep(), async {
        waits_for_a_lock(&pool).await;
        sqlx::query("INSERT INTO memory_quality_alarms(binding_id,code,active,changed_at) VALUES($1,'injection_low_precision',true,clock_timestamp())")
            .bind(binding).execute(&pool).await.unwrap();
        hold.rollback().await.unwrap();
    });
    assert_eq!(all, Ok(false));
    let state = || alarm_is_active(&pool, binding, "injection_low_precision");
    assert_eq!(state().await, Some(true));
    assert_eq!(sweep().await, Ok(true));
    assert_eq!(state().await, Some(false));
}

#[tokio::test]
async fn a_cancelled_quality_query_leaves_the_other_alarms_working() {
    let (pool, scratch) = ScratchDatabase::migrated("quality").await;
    let mut f = empty_fixture_with_pool(pool.clone()).await;
    let binding = f.scope.binding_id;
    // The stored state is the opposite of the current one for all three.
    sqlx::query("INSERT INTO memory_quality_alarms(binding_id,code,active) VALUES($1,'retrieval_partial',true),($1,'injection_low_precision',true),($1,'retrieval_low_precision',false)")
        .bind(binding).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_quality_runs(id,binding_id,kind,day,state,report) VALUES(gen_random_uuid(),$1,'live_v1',current_date,'completed','{\"status\":\"completed\",\"p_at_1\":0.1}')")
        .bind(binding).execute(&pool).await.unwrap();
    // A limit on lock waits cancels exactly the query that waits, however slow
    // the host is. The worker's own limit on a statement ends it the same way.
    let worker = sqlx::postgres::PgPoolOptions::new()
        .after_connect(|c, _| {
            Box::pin(async move {
                sqlx::query("SET lock_timeout='100ms'").execute(c).await?;
                Ok(())
            })
        })
        .connect(scratch.url())
        .await
        .unwrap();
    f.store = ItemStore::new(
        worker,
        crate::memory::store::items::AuthoritySelection::OwnedFixture,
    );
    let mut hold = pool.begin().await.unwrap();
    sqlx::query(ONLY_THE_QUALITY_QUERY)
        .execute(&mut *hold)
        .await
        .unwrap();
    let now = OffsetDateTime::now_utc();
    assert_eq!(alarms_due_at(f.store.context(), now).await.unwrap(), 1);
    let state = |code| alarm_is_active(&pool, binding, code);
    assert_eq!(state("retrieval_partial").await, Some(false));
    assert_eq!(state("retrieval_low_precision").await, Some(true));
    // Nothing is known about this one, so it stays as it was.
    assert_eq!(state("injection_low_precision").await, Some(true));
    // Health and the quality page answer too, with the stored alarm.
    let health = crate::memory::health::Health::new(f.store.clone())
        .health(&f.scope, &f.fence, true)
        .await
        .unwrap();
    assert_eq!(health["components"]["quality"]["active_alarms"], 2);
    let page = Quality::new(f.store.clone())
        .alarms(&f.scope, &f.fence)
        .await
        .unwrap();
    assert_eq!(page["missing_grade_telemetry"], false);
    hold.rollback().await.unwrap();
    // Asked again after five minutes instead of an hour.
    let soon = now + time::Duration::minutes(6);
    assert_eq!(alarms_due_at(f.store.context(), soon).await.unwrap(), 1);
    assert_eq!(state("injection_low_precision").await, Some(false));
}
