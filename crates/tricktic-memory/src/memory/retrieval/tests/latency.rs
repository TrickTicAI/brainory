//! Invented-data paired controls for EX-111. No provider or production access.
use super::*;

pub(super) async fn corpus(
    count: usize,
    vectors: usize,
) -> (crate::db::scratch::ScratchDatabase, Fixture) {
    let (pool, scratch) = crate::db::scratch::ScratchDatabase::migrated("latency").await;
    let f = empty_fixture_with_pool(pool).await;
    for batch in (0..count).step_by(100) {
        let mut versions = Vec::new();
        for i in batch..(batch + 100).min(count) {
            let mut r = f.record.clone();
            r.id = format!("mem_latency_{i:04}");
            r.lineage_id = Uuid::new_v4();
            r.title = format!("Synthetic retrieval fact {i}");
            let mut v = version(r);
            v.sources[0].id = format!("source-latency-{i}");
            versions.push(v);
        }
        import(&f, versions).await.unwrap();
    }
    sqlx::query("INSERT INTO memory_retrieval_vectors(tenant_id,item_id,item_revision,model_space,embedding) SELECT tenant_id,id,revision,$2,ARRAY[1.0,0.0]::double precision[] FROM memory_item_versions WHERE binding_id=$1 ORDER BY id LIMIT $3")
        .bind(f.scope.binding_id).bind(json!(races::space())).bind(vectors as i64).execute(&f.pool).await.unwrap();
    // Two independent synthetic receipts per item; same eligibility, precedence,
    // unknowns, exclusions and misses on both query variants.
    for n in 0..2 {
        let receipt = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_retrieval_receipts(id,binding_id,actor_id,purpose,source_revision,selection,learning_allowed,query_cluster) VALUES($1,$2,$3,'recall',1,'[]',true,'synthetic')")
            .bind(receipt).bind(f.scope.binding_id).bind(f.scope.actor_id).execute(&f.pool).await.unwrap();
        for (source, signal, score) in [
            ("judged.v1", "negative", -1.0),
            ("explicit.v1", "positive", 1.0),
            ("implicit.v2", "unknown", 0.0),
        ] {
            sqlx::query("INSERT INTO memory_feedback(id,binding_id,tenant_id,receipt_id,item_id,item_revision,source,signal,score,actor_id,excluded) SELECT gen_random_uuid(),binding_id,tenant_id,$2,id,revision,$3,$4,$5,$6,($7=1 AND id LIKE '%7') FROM memory_item_versions WHERE binding_id=$1")
                .bind(f.scope.binding_id).bind(receipt).bind(source).bind(signal).bind(score).bind(f.scope.actor_id).bind(n).execute(&f.pool).await.unwrap();
        }
    }
    (scratch, f)
}

async fn sql_variant(f: &Fixture, sql: &str, explain: bool, historical: bool) -> Value {
    sql_variant_for_vector(f, sql, explain, historical, &[1.0, 0.0], "synthetic").await
}

async fn sql_variant_for_vector(
    f: &Fixture,
    sql: &str,
    explain: bool,
    historical: bool,
    vector: &[f64],
    term: &str,
) -> Value {
    let sql = if explain {
        format!("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {sql}")
    } else {
        format!(
            "SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY t.payload->>'id'),'[]') FROM ({sql}) t"
        )
    };
    let mut tx = f.pool.begin().await.unwrap();
    sqlx::query("SET LOCAL jit=off")
        .execute(&mut *tx)
        .await
        .unwrap();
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
        .bind(term)
        .bind(vector)
        .bind(json!(ModelSpace {
            dimensions: vector.len(),
            ..races::space()
        }))
        .bind(Vec::<String>::new())
        .bind("synthetic")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    value
}

#[tokio::test]
async fn mem111_feedback_query_paired_work_and_fence_controls() {
    let mut evidence = Vec::new();
    let before = format!(
        include_str!("fixtures/candidates-mem111-baseline.sql"),
        VISIBLE = VISIBLE
    );
    let after = format!(
        include_str!("fixtures/candidates-mem111-experiment.sql"),
        VISIBLE = VISIBLE
    );
    for (count, vectors) in [(632, 613), (1164, 1142)] {
        let (_scratch, f) = corpus(count, vectors).await;
        // Fresh statistics first: an auto-analyze between samples would
        // change one query's plan and compare two different plans' work.
        sqlx::query("ANALYZE").execute(&f.pool).await.unwrap();
        for historical in [false, true] {
            let expected = sql_variant(&f, &before, false, historical).await;
            let actual = sql_variant(&f, &after, false, historical).await;
            assert_eq!(actual, expected, "candidate scores/precedence changed");
            assert!(!actual.as_array().unwrap().is_empty());
        }
        for sample in 0..3 {
            let (old, new) = if sample % 2 == 0 {
                (
                    sql_variant(&f, &before, true, false).await,
                    sql_variant(&f, &after, true, false).await,
                )
            } else {
                let new = sql_variant(&f, &after, true, false).await;
                (sql_variant(&f, &before, true, false).await, new)
            };
            let hits = |v: &Value| v[0]["Plan"]["Shared Hit Blocks"].as_u64().unwrap();
            eprintln!(
                "MEM111_SQL {}",
                json!({"rows":count,"vectors":vectors,
            "before_ms":old[0]["Execution Time"],"after_ms":new[0]["Execution Time"],
            "before_hits":hits(&old),"after_hits":hits(&new)})
            );
            assert!(
                hits(&new) < hits(&old),
                "paired query did not remove repeated work"
            );
            evidence.push(json!({"rows":count,"vectors":vectors,"sample":sample,
            "before_ms":old[0]["Execution Time"],"after_ms":new[0]["Execution Time"],
            "before_hits":hits(&old),"after_hits":hits(&new)}));
        }
        // Receipt invalidation and item erasure remain authoritative for votes.
        sqlx::query("UPDATE memory_retrieval_receipts SET invalidated=true WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .execute(&f.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id) SELECT tenant_id,binding_id,gen_random_uuid(),1,lineage_id FROM memory_item_versions WHERE binding_id=$1 ORDER BY id LIMIT 1")
            .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
        assert_eq!(
            sql_variant(&f, &after, false, false).await,
            sql_variant(&f, &before, false, false).await
        );
    }
    write_evidence("sql.json", &json!(evidence));
}

#[tokio::test]
async fn mem213_shortlist_preserves_exact_scores_at_the_cutoff_and_on_legacy_vectors() {
    let large = std::env::var_os("MEM213_LARGE_CORPUS").is_some();
    let count = if large { 2958 } else { 360 };
    let (_scratch, f) = corpus(count, 0).await;
    let dims = if large { 1024 } else { 32 };
    let mut vector = vec![0.0; dims];
    vector[0] = 1.0;
    let space = ModelSpace {
        dimensions: dims,
        ..races::space()
    };
    // Near ties collapse onto one float32 value, with the best double score
    // last by item id. Legacy magnitudes, zero norms and a clearly weaker
    // population exercise exact fallback, NULL ordering and real pruning.
    sqlx::query("INSERT INTO memory_retrieval_vectors(tenant_id,item_id,item_revision,model_space,embedding)
        SELECT tenant_id,id,revision,$2,
            (CASE WHEN n=0 THEN ARRAY[2.,0.] WHEN n=1 THEN ARRAY[0.,0.]
             WHEN n BETWEEN 2 AND 151 THEN ARRAY[0.5+n*1e-11,0.5]
             ELSE ARRAY[-0.5,0.5] END)::float8[] || array_fill(0.::float8, ARRAY[$3::integer-2])
        FROM (SELECT v.*,right(id,4)::integer n FROM memory_item_versions v WHERE binding_id=$1) t")
        .bind(f.scope.binding_id).bind(json!(space)).bind(dims as i32)
        .execute(&f.pool).await.unwrap();
    if large {
        // Dense, distinct synthetic vectors exercise the out-of-line storage
        // used by real embeddings. These rows stay below the exact-score ties.
        sqlx::query(
            "UPDATE memory_retrieval_vectors v SET embedding=ARRAY(
            SELECT CASE WHEN d=1 THEN -0.5 ELSE sin(d * 1.71 + right(v.item_id,4)::int) END
            FROM generate_series(1, $2) d) WHERE tenant_id=$1 AND right(item_id,4)::int>151",
        )
        .bind(f.scope.tenant_id)
        .bind(dims as i32)
        .execute(&f.pool)
        .await
        .unwrap();
    }
    sqlx::query("ANALYZE").execute(&f.pool).await.unwrap();
    // EX-126 added only the empty-identifier short circuit to this frozen SQL.
    let before = format!(include_str!("fixtures/candidates-mem126-baseline.sql"), VISIBLE=VISIBLE)
        .replace("memory_identifier_tier($14::text[],v.identifiers)",
            "(CASE WHEN cardinality($14::text[])=0 THEN 1 ELSE memory_identifier_tier($14::text[],v.identifiers) END)");
    let after = format!(include_str!("../candidates.sql"), VISIBLE = VISIBLE);
    let expected = sql_variant_for_vector(&f, &before, false, false, &vector, "synthetic").await;
    let actual = sql_variant_for_vector(&f, &after, false, false, &vector, "synthetic").await;
    assert_eq!(actual, expected);
    let rows = actual.as_array().unwrap();
    assert_eq!(
        rows.iter().filter(|r| r["semantic"].is_number()).count(),
        100
    );
    for id in ["mem_latency_0000", "mem_latency_0151"] {
        assert!(rows
            .iter()
            .any(|r| r["payload"]["id"] == id && r["semantic"].is_number()));
    }
    let rare = sql_variant_for_vector(&f, &before, false, false, &vector, "17").await;
    assert_eq!(
        sql_variant_for_vector(&f, &after, false, false, &vector, "17").await,
        rare
    );
    if large {
        for (name, sql) in [("before", &before), ("after", &after)] {
            let plan = sql_variant_for_vector(&f, sql, true, false, &vector, "synthetic").await;
            eprintln!(
                "MEM213 {name}: {count} vectors x {dims}, {} ms, {} shared hits",
                plan[0]["Execution Time"], plan[0]["Plan"]["Shared Hit Blocks"]
            );
        }
    }
}

pub(super) fn write_evidence(name: &str, value: &Value) {
    if let Some(directory) = std::env::var_os("MEM111_EVIDENCE_DIR") {
        let directory = std::path::Path::new(&directory);
        std::fs::create_dir_all(directory).unwrap();
        std::fs::write(
            directory.join(name),
            serde_json::to_vec_pretty(value).unwrap(),
        )
        .unwrap();
    }
}
