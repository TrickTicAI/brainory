//! Opt-in disposable hosting query plans, outside measured workload intervals.
use super::*;
use crate::memory::store::items::VISIBLE;

fn nodes(plan: &Value, output: &mut Vec<Value>) {
    let keys = [
        "Node Type",
        "Join Type",
        "Alias",
        "Plan Rows",
        "Relation Name",
        "Index Name",
        "CTE Name",
        "Actual Total Time",
        "Actual Rows",
        "Actual Loops",
        "Rows Removed by Filter",
        "Rows Removed by Join Filter",
        "Shared Hit Blocks",
        "Shared Read Blocks",
    ];
    let mut row = serde_json::Map::new();
    for key in keys {
        if let Some(value) = plan.get(key) {
            row.insert(key.into(), value.clone());
        }
    }
    output.push(Value::Object(row));
    if let Some(children) = plan["Plans"].as_array() {
        for child in children {
            nodes(child, output);
        }
    }
}

pub(super) async fn explain(f: &Fixture, phase: &str) -> Vec<Value> {
    let mut deletion_scans = Vec::new();
    let sql = format!(
        include_str!("../../retrieval/candidates.sql"),
        VISIBLE = VISIBLE
    );
    for mode in ["force_custom_plan", "force_generic_plan"] {
        let mut tx = f.pool.begin().await.unwrap();
        sqlx::query("SET LOCAL jit=off")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(&format!("SET LOCAL plan_cache_mode={mode}"))
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(&format!("PREPARE mem113_plan AS {sql}"))
            .execute(&mut *tx)
            .await
            .unwrap();
        let cluster =
            crate::memory::feedback::policy::memory_query_cluster("synthetic agent 0 task 0")
                .unwrap();
        assert!(cluster
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == ' '));
        let execute = format!("EXECUTE mem113_plan('{}','{}',ARRAY['normal','internal'],NULL,clock_timestamp(),NULL,ARRAY[]::text[],false,NULL,NULL,'synthetic | agent | task',NULL,NULL,ARRAY[]::text[],'{cluster}')", f.scope.tenant_id, f.scope.binding_id);
        let plan: Value = sqlx::query_scalar(&format!(
            "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {execute}"
        ))
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        let mut summary = Vec::new();
        nodes(&plan[0]["Plan"], &mut summary);
        deletion_scans.extend(summary.iter().filter(|n| n["Alias"] == "d").cloned());
        summary.retain(|n| {
            n["Alias"] == "d"
                || n["Actual Loops"].as_f64().unwrap_or(0.0)
                    * n["Actual Total Time"].as_f64().unwrap_or(0.0)
                    > 10.0
        });
        println!(
            "HOSTING_PLAN {}",
            serde_json::json!({"phase":phase,"mode":mode,
            "execution_ms":plan[0]["Execution Time"],"planning_ms":plan[0]["Planning Time"],
            "nodes":summary,"limitations":"invented data; post-measurement/no competing writer; node spans overlap"})
        );
        sqlx::query("DEALLOCATE mem113_plan")
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.rollback().await.unwrap();
    }
    deletion_scans
}

#[tokio::test]
async fn hosting_deleted_lineage_index_bounds_analyzed_scan_work() {
    let f = fixture().await;
    corpus(&f, 2001).await;
    // Remove only the migration's index in this disposable database. No query
    // or visibility predicate changes between the paired executions.
    sqlx::query("DROP INDEX memory_item_deleted_lineage")
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("ANALYZE memory_item_versions")
        .execute(&f.pool)
        .await
        .unwrap();
    let before = explain(&f, "analyzed_without_index").await;
    sqlx::raw_sql(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../migrations/20261106011300_memory_deleted_lineage_lookup.sql"
    )))
    .execute(&f.pool)
    .await
    .unwrap();
    let after = explain(&f, "indexed_deleted_lineage").await;
    // The unindexed plan can now use the lineage/revision index. Measure
    // the deletion predicate itself, independently of lexical/feedback work.
    assert_eq!(before.len(), 2, "expected one deletion scan per plan mode");
    assert_eq!(after.len(), 2, "expected one deletion scan per plan mode");
    let blocks = |n: &Value| {
        n["Shared Hit Blocks"].as_u64().unwrap() + n["Shared Read Blocks"].as_u64().unwrap()
    };
    for (old, new) in before.iter().zip(&after) {
        assert_eq!(new["Index Name"], "memory_item_deleted_lineage");
        assert!(blocks(new) <= 4 * 2001, "unbounded deletion probes: {new}");
        assert!(
            blocks(new) < blocks(old),
            "partial index did not reduce deletion work: {old} -> {new}"
        );
    }
}

/// Observe recovery completion without quantizing it to the resource window.
/// A completed query returning no pending jobs is a conservative upper bound;
/// no job timestamp is mistaken for the transaction's committed completion.
pub(super) async fn observe_drain<F, Fut>(remaining: Duration, mut pending: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    tokio::time::timeout(remaining, async {
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            if !pending().await {
                break;
            }
        }
    })
    .await
    .is_ok()
}

#[tokio::test(start_paused = true)]
async fn hosting_drain_observation_is_bounded_and_not_window_quantized() {
    let started = tokio::time::Instant::now();
    let mut calls = 0;
    assert!(
        observe_drain(Duration::from_secs(30), || {
            calls += 1;
            std::future::ready(calls < 3)
        })
        .await
    );
    assert_eq!(calls, 3);
    assert_eq!(started.elapsed(), Duration::from_millis(200));
    assert!(!observe_drain(Duration::from_secs(1), || std::future::ready(true)).await);
    // A stalled read is missing completion evidence, never a drained queue.
    assert!(!observe_drain(Duration::from_secs(1), std::future::pending::<bool>).await);
}

pub(super) async fn profile_timing(f: &Fixture, profile: &str, dispatch: &str) {
    if std::env::var("TRICKTIC_HOSTING_TIMING_DIAGNOSTICS").as_deref() != Ok("1") {
        return;
    }
    let timing: Value = sqlx::query_scalar(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../scripts/dev/memory-evaluation/hosting-timing.sql"
    )))
    .bind(f.scope.binding_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    println!(
        "HOSTING_PROFILE_TIMING {}",
        serde_json::json!({
        "profile":profile,"dispatch":dispatch,"timing":timing})
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "opt-in paired stage diagnostic, not C8 qualification"]
async fn hosting_many_agent_stage_diagnostic() {
    for mode in [
        startup::runner::Mode::Independent,
        startup::runner::Mode::Shared,
    ] {
        let row = profile("many-agent", 16, 32, mode).await;
        println!("HOSTING_DIAGNOSTIC {row}");
    }
}
