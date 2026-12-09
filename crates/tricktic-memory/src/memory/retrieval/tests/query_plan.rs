//! Frozen before/after query comparison on invented data; no production copy.
use super::*;

#[tokio::test]
async fn candidate_plan_preserves_large_corpus_results_with_less_repeated_work() {
    // Keep the bulk import and its planner statistics isolated from concurrent lookups.
    let (pool, _scratch) = crate::db::scratch::ScratchDatabase::migrated("candidateplan").await;
    let f = empty_fixture_with_pool(pool).await;
    for batch in 0..6 {
        let mut items = Vec::new();
        for n in batch * 200..((batch + 1) * 200).min(1100) {
            let mut r = f.record.clone();
            r.id = format!("mem_plan_{n:04}");
            r.lineage_id = Uuid::new_v4();
            r.title = format!("Synthetic retrieval fact {n}");
            if n < 200 {
                r.title.push_str(" EX-86");
            } else if n < 400 {
                r.title.push_str(" EX-87");
            }
            r.content = "Synthetic cache retrieval policy observation. ".repeat(40);
            let mut v = version(r);
            v.sources[0].id = format!("source-plan-{n}");
            items.push(v);
        }
        import(&f, items).await.unwrap();
    }
    let space = ModelSpace {
        dimensions: 256,
        ..races::space()
    };
    let mut vector = vec![0.0; 256];
    vector[0] = 1.0;
    sqlx::query("INSERT INTO memory_retrieval_vectors(tenant_id,item_id,item_revision,model_space,embedding) SELECT tenant_id,id,revision,$2,$3 FROM memory_item_versions WHERE binding_id=$1 ORDER BY id LIMIT 594")
        .bind(f.scope.binding_id).bind(serde_json::to_value(&space).unwrap()).bind(&vector).execute(&f.pool).await.unwrap();
    let before = format!(
        include_str!("fixtures/candidates-v5.sql"),
        VISIBLE = VISIBLE
    );
    let after = format!(include_str!("../candidates.sql"), VISIBLE = VISIBLE);
    let merged = format!(
        include_str!("fixtures/candidates-mem92-baseline.sql"),
        VISIBLE = VISIBLE
    );
    let at = OffsetDateTime::now_utc();
    for query_identifiers in [vec![], vec!["unit:EX-86".to_string()]] {
        for semantic in [false, true] {
            let mut expected = None;
            for (name, sql) in [("before", &before), ("merged", &merged), ("after", &after)] {
                if std::env::var_os("MEM92_PROFILE").is_some() && name != "before" {
                    profile_candidate(
                        &f,
                        sql,
                        name,
                        &vector,
                        &space,
                        &query_identifiers,
                        semantic,
                        at,
                    )
                    .await;
                }
                let sql = format!("SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY t.payload->>'id'),'[]'::jsonb) FROM ({sql}) t");
                let started = std::time::Instant::now();
                let value: Value = sqlx::query_scalar(&sql)
                    .bind(f.scope.tenant_id)
                    .bind(f.scope.binding_id)
                    .bind(&f.scope.sensitivities)
                    .bind(None::<OffsetDateTime>)
                    .bind(at)
                    .bind(None::<String>)
                    .bind(Vec::<String>::new())
                    .bind(false)
                    .bind(None::<String>)
                    .bind(None::<String>)
                    .bind("synthetic | cache")
                    .bind(semantic.then_some(&vector))
                    .bind(semantic.then(|| serde_json::to_value(&space).unwrap()))
                    .bind(&query_identifiers)
                    .bind("synthetic-cluster")
                    .fetch_one(&f.pool)
                    .await
                    .unwrap();
                eprintln!(
                "EX-86 candidate plan {name}, identifiers={}, semantic={semantic}, rows={}, elapsed_ms={}",
                !query_identifiers.is_empty(),
                value.as_array().unwrap().len(),
                started.elapsed().as_millis()
            );
                assert_eq!(value.as_array().unwrap().len(), 100);
                if !query_identifiers.is_empty() {
                    assert!(value.as_array().unwrap().iter().all(|row| {
                        row["payload"]["title"].as_str().unwrap().contains("EX-86")
                    }));
                }
                if let Some(ref expected) = expected {
                    assert_eq!(&value, expected);
                } else {
                    expected = Some(value);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn profile_candidate(
    f: &Fixture,
    sql: &str,
    name: &str,
    vector: &[f64],
    space: &ModelSpace,
    identifiers: &[String],
    semantic: bool,
    at: OffsetDateTime,
) {
    // Same visibility and current snapshot on each side; keep EX-86 JIT policy.
    let mut access = f.retrieval.gate(&f.scope, &f.fence).await.unwrap();
    sqlx::query("SET LOCAL jit=off")
        .execute(&mut *access.tx)
        .await
        .unwrap();
    let mut plans = Vec::new();
    for _ in 0..22 {
        let plan: Value =
            sqlx::query_scalar(&format!("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {sql}"))
                .bind(f.scope.tenant_id)
                .bind(f.scope.binding_id)
                .bind(&f.scope.sensitivities)
                .bind(None::<OffsetDateTime>)
                .bind(at)
                .bind(None::<String>)
                .bind(Vec::<String>::new())
                .bind(false)
                .bind(None::<String>)
                .bind(None::<String>)
                .bind("synthetic | cache")
                .bind(semantic.then_some(vector))
                .bind(semantic.then(|| serde_json::to_value(space).unwrap()))
                .bind(identifiers)
                .bind("synthetic-cluster")
                .fetch_one(&mut *access.tx)
                .await
                .unwrap();
        plans.push(plan[0].clone());
    }
    plans.remove(0);
    let mut elapsed = plans
        .iter()
        .map(|p| p["Execution Time"].as_f64().unwrap())
        .collect::<Vec<_>>();
    elapsed.sort_by(f64::total_cmp);
    eprintln!(
        "MEM92_SQL_AGGREGATE {}",
        json!({"variant":name,"semantic":semantic,"identifier_filter":!identifiers.is_empty(),
        "rows":1100,"dimensions":space.dimensions,"vector_rows":594,"samples":elapsed.len(),
        "p50_ms":elapsed[10],"p95_ms":elapsed[19],"p99_ms":elapsed[20],
        "shared_hit_blocks_mean":plans.iter().map(|p|p["Plan"]["Shared Hit Blocks"].as_f64().unwrap_or(0.0)).sum::<f64>()/plans.len() as f64,
        "shared_read_blocks_mean":plans.iter().map(|p|p["Plan"]["Shared Read Blocks"].as_f64().unwrap_or(0.0)).sum::<f64>()/plans.len() as f64,
        "jit":false,"limitations":"synthetic serving SQL on a shared host; CPU and peak backend memory not inferred from elapsed time"})
    );
    access.commit().await.unwrap();
}

// Even a small invented corpus can reproduce the compilation overhead by
// lowering the JIT cost thresholds. The live custom plan crossed the real
// thresholds; do not copy production rows into a test to reproduce that.
#[tokio::test]
async fn candidate_query_avoids_jit_and_restores_the_pooled_connection_setting() {
    let mut f = fixture().await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with((*f.pool.connect_options()).clone())
        .await
        .unwrap();
    f.pool = pool.clone();
    f.store = ItemStore::new(pool.clone(), AuthoritySelection::OwnedFixture);
    f.retrieval.store = f.store.clone();
    sqlx::query("SET jit=on").execute(&pool).await.unwrap();
    let mut a = f.retrieval.gate(&f.scope, &f.fence).await.unwrap();
    for setting in [
        "SET LOCAL plan_cache_mode=force_custom_plan",
        "SET LOCAL jit_above_cost=0",
        "SET LOCAL jit_inline_above_cost=0",
        "SET LOCAL jit_optimize_above_cost=0",
    ] {
        sqlx::query(setting).execute(&mut *a.tx).await.unwrap();
    }
    let available: bool = sqlx::query_scalar("SELECT pg_jit_available()")
        .fetch_one(&mut *a.tx)
        .await
        .unwrap();
    let before = explain_candidate(&mut a, &f).await;
    let rows = f
        .retrieval
        .candidates(&mut a, &query(), None)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0.id, f.record.id);
    assert_eq!(rows[0].0.content, f.record.content);
    let after = explain_candidate(&mut a, &f).await;
    if available {
        assert!(before[0]["JIT"]["Functions"].as_u64().unwrap_or(0) > 0);
    }
    assert!(
        after[0].get("JIT").is_none(),
        "candidate execution compiled JIT functions"
    );
    assert_eq!(
        before[0]["Plan"]["Actual Rows"],
        after[0]["Plan"]["Actual Rows"]
    );
    eprintln!(
        "EX-86 synthetic candidate JIT: available={available}, before_ms={}, after_ms={}",
        before[0]["Execution Time"], after[0]["Execution Time"]
    );
    a.commit().await.unwrap();
    // One connection makes this a check of the exact session we just used.
    let restored: String = sqlx::query_scalar("SHOW jit")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        restored, "on",
        "query tuning leaked into the pooled session"
    );
    let mut interrupted = f.retrieval.gate(&f.scope, &f.fence).await.unwrap();
    f.retrieval
        .candidates(&mut interrupted, &query(), None)
        .await
        .unwrap();
    drop(interrupted);
    let restored: String = sqlx::query_scalar("SHOW jit")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(restored, "on", "cancelled lookup leaked query tuning");
}

async fn explain_candidate(a: &mut Access, f: &Fixture) -> Value {
    let candidate_sql = format!(include_str!("../candidates.sql"), VISIBLE = VISIBLE);
    let sql = format!("EXPLAIN (ANALYZE, FORMAT JSON) {candidate_sql}");
    sqlx::query_scalar(&sql)
        .bind(f.scope.tenant_id)
        .bind(f.scope.binding_id)
        .bind(&f.scope.sensitivities)
        .bind(None::<OffsetDateTime>)
        .bind(OffsetDateTime::now_utc())
        .bind(None::<String>)
        .bind(Vec::<String>::new())
        .bind(false)
        .bind(None::<String>)
        .bind(None::<String>)
        .bind("synthetic")
        .bind(None::<Vec<f64>>)
        .bind(None::<Value>)
        .bind(Vec::<String>::new())
        .bind("synthetic-cluster")
        .fetch_one(&mut *a.tx)
        .await
        .unwrap()
}
