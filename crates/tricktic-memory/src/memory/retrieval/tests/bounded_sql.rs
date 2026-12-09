//! SQL execution evidence on invented rows; no elapsed-time correctness assertion.
use super::*;

async fn run(
    f: &Fixture,
    sql: &str,
    explain: bool,
    ids: Vec<String>,
    historical: bool,
) -> std::result::Result<Value, sqlx::Error> {
    let mut tx = f.pool.begin().await?;
    sqlx::query("SET LOCAL jit=off").execute(&mut *tx).await?;
    let sql = if explain {
        format!("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {sql}")
    } else {
        format!(
            "SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY t.payload->>'id'),'[]') FROM ({sql}) t"
        )
    };
    let at = OffsetDateTime::now_utc();
    let value = sqlx::query_scalar(&sql)
        .bind(f.scope.tenant_id)
        .bind(f.scope.binding_id)
        .bind(&f.scope.sensitivities)
        .bind(historical.then_some(at))
        .bind(at)
        .bind(None::<String>)
        .bind(Vec::<String>::new())
        .bind(false)
        .bind(None::<String>)
        .bind(None::<String>)
        .bind("synthetic | agent | task")
        .bind(None::<Vec<f64>>)
        .bind(None::<Value>)
        .bind(ids)
        .bind("synthetic")
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;
    Ok(value)
}

#[tokio::test]
async fn mem126_empty_identifier_sql_avoids_per_row_function_calls() {
    let (_scratch, f) = latency::corpus(2000, 0).await;
    // Match the provider-free hosting case first, then exercise eligible votes.
    // Retain the helper's votes for parity below; they are all invented.
    let before = format!(
        include_str!("fixtures/candidates-mem126-baseline.sql"),
        VISIBLE = VISIBLE
    );
    let after = format!(include_str!("../candidates.sql"), VISIBLE = VISIBLE);
    for ids in [vec![], vec!["unit:EX-126".to_string()]] {
        for historical in [false, true] {
            assert_eq!(
                run(&f, &after, false, ids.clone(), historical)
                    .await
                    .unwrap(),
                run(&f, &before, false, ids.clone(), historical)
                    .await
                    .unwrap()
            );
        }
    }
    for feedback in [true, false] {
        if !feedback {
            sqlx::query("DELETE FROM memory_feedback WHERE binding_id=$1")
                .bind(f.scope.binding_id)
                .execute(&f.pool)
                .await
                .unwrap();
        }
        for sample in 0..3 {
            let mut metrics = serde_json::Map::new();
            for (name, sql) in if sample % 2 == 0 {
                [("before", &before), ("after", &after)]
            } else {
                [("after", &after), ("before", &before)]
            } {
                let plan = run(&f, sql, true, vec![], false).await.unwrap();
                metrics.insert(name.into(), json!({"execution_ms":plan[0]["Execution Time"],
                    "planning_ms":plan[0]["Planning Time"], "shared_hits":plan[0]["Plan"]["Shared Hit Blocks"],
                    "rows":plan[0]["Plan"]["Actual Rows"]}));
            }
            eprintln!(
                "MEM126_SQL {}",
                json!({"items":2000,"provider":false,"feedback":feedback,"sample":sample,"metrics":metrics})
            );
        }
    }
    for mode in ["force_custom_plan", "force_generic_plan"] {
        for (name, sql) in [("before", &before), ("after", &after)] {
            let mut tx = f.pool.begin().await.unwrap();
            sqlx::query("SET LOCAL jit=off")
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query(&format!("SET LOCAL plan_cache_mode={mode}"))
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query(&format!("PREPARE mem126_plan AS {sql}"))
                .execute(&mut *tx)
                .await
                .unwrap();
            let execute = format!("EXECUTE mem126_plan('{}','{}',ARRAY['normal','internal'],NULL,clock_timestamp(),NULL,ARRAY[]::text[],false,NULL,NULL,'synthetic | agent | task',NULL,NULL,ARRAY[]::text[],'synthetic')", f.scope.tenant_id, f.scope.binding_id);
            let plan: Value = sqlx::query_scalar(&format!(
                "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {execute}"
            ))
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            eprintln!(
                "MEM126_PREPARED {}",
                json!({"mode":mode,"variant":name,
                "execution_ms":plan[0]["Execution Time"],"planning_ms":plan[0]["Planning Time"],
                "shared_hits":plan[0]["Plan"]["Shared Hit Blocks"],"rows":plan[0]["Plan"]["Actual Rows"]})
            );
            sqlx::query("DEALLOCATE mem126_plan")
                .execute(&mut *tx)
                .await
                .unwrap();
            tx.rollback().await.unwrap();
        }
    }
    // Deterministic work guard: only this disposable DB replaces the expensive
    // function with a sentinel. Empty identifiers must not invoke it per row.
    sqlx::query("ALTER FUNCTION memory_identifier_tier(text[],text[]) RENAME TO mem126_original_identifier_tier")
        .execute(&f.pool).await.unwrap();
    sqlx::query("CREATE FUNCTION memory_identifier_tier(requested text[],actual text[]) RETURNS integer LANGUAGE plpgsql AS $$ BEGIN IF cardinality(requested)=0 THEN RAISE EXCEPTION 'empty identifier work'; END IF; RETURN mem126_original_identifier_tier(requested,actual); END $$")
        .execute(&f.pool).await.unwrap();
    assert!(
        run(&f, &before, false, vec![], false).await.is_err(),
        "baseline must reach the work sentinel"
    );
    let value = run(&f, &after, false, vec![], false)
        .await
        .expect("empty identifier query did redundant per-row work");
    assert_eq!(value.as_array().unwrap().len(), 100);
    // Nonempty identifiers continue through the original function and filters.
    assert_eq!(
        run(&f, &after, false, vec!["unit:EX-126".into()], false)
            .await
            .unwrap(),
        run(&f, &before, false, vec!["unit:EX-126".into()], false)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn mem113_batched_delivery_preserves_versions_sources_and_visibility() {
    use crate::memory::retrieval::hydration::Batch;
    let f = empty_fixture().await;
    let mut versions = Vec::new();
    for n in 0..130 {
        let mut record = f.record.clone();
        record.id = format!("batch-item-{n:03}");
        record.lineage_id = Uuid::new_v4();
        let mut v = version(record);
        v.sources[0].id = format!("source-z-{n}");
        let mut other = v.sources[0].clone();
        other.id = format!("source-a-{n}");
        other.incarnation_id = Uuid::new_v4();
        other.evidence_note = Some("Distinct invented provenance".into());
        v.sources.push(other);
        versions.push(v);
    }
    import(&f, versions.clone()).await.unwrap();
    let ids = versions
        .iter()
        .map(|v| v.record.id.as_str())
        .collect::<Vec<_>>();
    let mut a = f.retrieval.gate(&f.scope, &f.fence).await.unwrap();
    let batch = Batch::load(&mut a, &ids).await.unwrap();
    // Cross the 64-item transport bound and preserve full provenance, ordering,
    // history fields, repeated requests and even items omitted by output budget.
    for id in ids.iter().rev().chain(ids.iter().take(2)) {
        let row = a.stored(id).await.unwrap();
        let old = a.hydrate(row).await.unwrap();
        let new = batch
            .hydrate(&mut a, batch.stored(id).unwrap())
            .await
            .unwrap();
        assert_eq!(new, old);
        assert_eq!(new.sources.len(), 2);
        assert!(new.sources[0].id.starts_with("source-a"));
    }
    a.tx.rollback().await.unwrap();
    let foreign = empty_fixture_with_pool(f.pool.clone()).await;
    let mut other = foreign.record.clone();
    other.id = "foreign-batch-item".into();
    import(&foreign, vec![version(other)]).await.unwrap();
    // An erasure fence, foreign tenant and missing ID all remain invisible.
    sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id) VALUES($1,$2,$3,1,$4)")
        .bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(Uuid::new_v4())
        .bind(versions[0].record.lineage_id).execute(&f.pool).await.unwrap();
    let mut a = f.retrieval.gate(&f.scope, &f.fence).await.unwrap();
    let wanted = [ids[0], ids[1], "foreign-batch-item", "missing-batch-item"];
    let batch = Batch::load(&mut a, &wanted).await.unwrap();
    for id in [wanted[0], wanted[2], wanted[3]] {
        assert!(matches!(a.stored(id).await, Err(Error::NotFound)));
        assert!(matches!(batch.stored(id), Err(Error::NotFound)));
    }
    assert!(batch.stored(wanted[1]).is_ok());
    a.tx.rollback().await.unwrap();
}
