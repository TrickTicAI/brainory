//! EX-297: the stored search document answers exactly like the released query
//! that rebuilt it from every payload. Invented data only.
use super::*;

const WORDS: [&str; 24] = [
    "the",
    "cache",
    "deploy",
    "retry_queue",
    "worker",
    "release",
    "EX-12",
    "EX-13",
    "PR #44",
    "ADR-7",
    "docs/ops/deploy.md",
    "crates/engine/src/lib.rs",
    "host build-server",
    "queue",
    "retry",
    "well-known",
    "https://example.com/a/b",
    "זיכרון",
    "timeout",
    "a_b",
    "budget",
    "metrix",
    "index",
    "vector",
];

/// Deterministic, repeatable variety without a random dependency.
fn next(state: &mut u64) -> usize {
    *state = state
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    (*state >> 33) as usize
}

async fn corpus(f: &Fixture, space: &ModelSpace) {
    let mut state = 297;
    for batch in 0..4 {
        let mut items = Vec::new();
        for n in batch * 150..(batch + 1) * 150 {
            let mut r = f.record.clone();
            r.id = format!("mem_search_{n:04}");
            r.lineage_id = Uuid::new_v4();
            let mut text = |count: usize| {
                (0..count)
                    .map(|_| WORDS[next(&mut state) % WORDS.len()])
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            r.title = format!("Invented {n} {}", text(3));
            r.summary = text(4);
            // A few long documents move out of line.
            r.content = if n % 97 == 0 {
                (0..900).map(|w| format!("unique{n}x{w} cache ")).collect()
            } else {
                text(5 + n % 60)
            };
            if n % 11 == 0 {
                r.valid_until = Some("2026-01-02T00:00:00Z".into());
            }
            let mut v = version(r);
            v.sources[0].id = format!("source-search-{n}");
            items.push(v);
        }
        import(f, items).await.unwrap();
    }
    // Close neighbours that half precision cannot order, short and unguarded
    // vectors that get no estimate, a zero vector and items without a vector.
    sqlx::query(
        "INSERT INTO memory_retrieval_vectors(tenant_id,item_id,item_revision,model_space,embedding)
        SELECT tenant_id,id,revision,$2,ARRAY(SELECT CASE
            WHEN n%50=1 THEN 0.001*sin(d+n) WHEN n%50=2 THEN 3*cos(d*n) WHEN n%50=3 THEN 0
            WHEN n<350 THEN cos(d)+1e-6*sin(d*n) ELSE cos(d)+0.4*sin(d*n) END::float8/8
            FROM generate_series(1,64) d)
        FROM (SELECT v.*,right(id,4)::int n FROM memory_item_versions v WHERE binding_id=$1) t WHERE n%50<>4",
    )
    .bind(f.scope.binding_id)
    .bind(json!(space))
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query("ANALYZE").execute(&f.pool).await.unwrap();
}

struct Lookup<'a> {
    query: &'a str,
    identifiers: &'a [&'a str],
    vector: Option<&'a [f64]>,
    historical: bool,
}

async fn rows(f: &Fixture, sql: &str, space: &ModelSpace, mode: &str, q: &Lookup<'_>) -> Value {
    let mut tx = f.pool.begin().await.unwrap();
    for setting in [
        "SET LOCAL jit=off".to_string(),
        format!("SET LOCAL plan_cache_mode={mode}"),
    ] {
        sqlx::query(&setting).execute(&mut *tx).await.unwrap();
    }
    let at = OffsetDateTime::now_utc();
    // jsonb prints the shortest exact form, so equal text means equal bits.
    let sql = format!("SELECT coalesce(jsonb_agg(to_jsonb(t)),'[]') FROM ({sql}) t");
    let value = sqlx::query_scalar(&sql)
        .bind(f.scope.tenant_id)
        .bind(f.scope.binding_id)
        .bind(&f.scope.sensitivities)
        .bind(q.historical.then_some(at))
        .bind(at)
        .bind(None::<String>)
        .bind(Vec::<String>::new())
        .bind(false)
        .bind(None::<String>)
        .bind(None::<String>)
        .bind(crate::memory::retrieval::query::tsquery(q.query))
        .bind(q.vector)
        .bind(q.vector.map(|_| json!(space)))
        .bind(
            q.identifiers
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>(),
        )
        .bind("synthetic")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    value
}

#[tokio::test]
async fn stored_search_documents_return_the_released_rows_scores_and_order() {
    let (pool, _scratch) = crate::db::scratch::ScratchDatabase::migrated("searchdocs").await;
    let f = empty_fixture_with_pool(pool).await;
    let space = ModelSpace {
        dimensions: 64,
        ..races::space()
    };
    corpus(&f, &space).await;
    let released = format!(
        include_str!("fixtures/candidates-mem297-baseline.sql"),
        VISIBLE = VISIBLE
    );
    let stored = format!(include_str!("../candidates.sql"), VISIBLE = VISIBLE);
    let near = (1..=64)
        .map(|d| f64::from(d).cos() / 8.0)
        .collect::<Vec<_>>();
    let tiny = near.iter().map(|x| x * 1e-3).collect::<Vec<_>>();
    let large = near.iter().map(|x| x * 100.0).collect::<Vec<_>>();
    let mut compared = 0;
    for query in [
        "the cache",
        "retry_queue timeout",
        "a_b",
        "deploy the release worker to host build-server with well-known budget metrix index vector",
        "זיכרון EX-12",
        "nothing matches this",
        "!!",
    ] {
        for identifiers in [
            &[][..],
            &["unit:EX-12"],
            &["project:metrix", "pr:44"],
            &["path:docs/ops/deploy.md", "adr:ADR-7", "unit:EX-999"],
            &["other:unknown"],
        ] {
            // Every vector meets every identifier filter and every query over
            // the whole run; the full product would only repeat work.
            for turn in [0, 2] {
                let vector = [None, Some(&near[..]), Some(&tiny[..]), Some(&large[..])]
                    [(compared / 2 + turn) % 4];
                let q = Lookup {
                    query,
                    identifiers,
                    vector,
                    historical: compared % 3 == 2,
                };
                let expected = rows(&f, &released, &space, "force_custom_plan", &q).await;
                let mode = ["force_custom_plan", "force_generic_plan"][compared % 2];
                assert_eq!(
                    rows(&f, &stored, &space, mode, &q).await,
                    expected,
                    "{query} {identifiers:?}"
                );
                compared += 1;
            }
        }
    }
    // The cheap bound must never be below the exact rank it stands in for.
    let (checked, below): (i64, i64) = sqlx::query_as(
        "SELECT count(*),count(*) FILTER (WHERE -(d.terms <#> memory_search_query_terms(q))*0.1001 < ts_rank_cd(d.document,q))
         FROM memory_search_documents d,unnest($1::text[]) t,to_tsquery('simple',t) q",
    )
    .bind(["the cache", "retry_queue a_b", "well-known EX-12 docs/ops/deploy.md"].map(crate::memory::retrieval::query::tsquery).to_vec())
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert!(checked > 1500);
    assert_eq!(below, 0);
}

/// Stored documents, and how many differ from what their payload says now.
async fn documents(f: &Fixture) -> (i64, i64) {
    sqlx::query_as(
        "SELECT count(d.item_id),count(*) FILTER (WHERE d.item_id IS NULL OR d IS DISTINCT FROM
           memory_search_document(v.tenant_id,v.binding_id,v.id,v.payload))
         FROM memory_item_versions v LEFT JOIN memory_search_documents d ON d.tenant_id=v.tenant_id AND d.item_id=v.id
         WHERE v.binding_id=$1 AND v.payload IS NOT NULL",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&f.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn search_document_follows_insert_edit_and_erasure() {
    let f = fixture().await;
    assert_eq!(documents(&f).await, (1, 0));
    // An edit closes the old version and appends its successor; both stay searchable
    // in their own time.
    let mut tx = f.pool.begin().await.unwrap();
    sqlx::query("UPDATE memory_item_versions SET recorded_until=greatest(clock_timestamp(),recorded_from),is_latest=false,successor_id='mem_search_next' WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO memory_item_versions(tenant_id,binding_id,id,lineage_id,revision,predecessor_id,recorded_from,created_at,is_latest,status,sensitivity,applicability_key,payload)
        SELECT tenant_id,binding_id,'mem_search_next',lineage_id,revision+1,id,recorded_until,created_at,true,status,sensitivity,applicability_key,
          payload||'{\"id\":\"mem_search_next\",\"content\":\"replacement wording\"}' FROM memory_item_versions WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(documents(&f).await, (2, 0));
    let found: Vec<String> = sqlx::query_scalar("SELECT item_id FROM memory_search_documents WHERE document @@ to_tsquery('simple','replacement')")
        .fetch_all(&f.pool).await.unwrap();
    assert!(found.contains(&"mem_search_next".to_string()));
    // The fence hides a lineage before its payloads are cleared. Nothing derived
    // from it may stay behind at either step.
    let left = || {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM memory_search_documents WHERE binding_id=$1",
        )
        .bind(f.scope.binding_id)
        .fetch_one(&f.pool)
    };
    assert_eq!(left().await.unwrap(), 2);
    sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id) VALUES($1,$2,$3,1,$4)")
        .bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(Uuid::new_v4()).bind(f.record.lineage_id)
        .execute(&f.pool).await.unwrap();
    assert_eq!(left().await.unwrap(), 0);
    let absent = || f.retrieval.verify_derived_absent(&f.scope, &f.fence);
    assert!(absent().await.unwrap());
    sqlx::query("UPDATE memory_item_versions SET payload=NULL,entity_id=NULL,attribute_key=NULL WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    assert_eq!(left().await.unwrap(), 0);
    // The erasure check must notice a copy that some path left behind.
    sqlx::query("INSERT INTO memory_search_documents SELECT d.* FROM memory_search_document($1,$2,'mem_search_next','{\"title\":\"left behind\"}') d")
        .bind(f.scope.tenant_id).bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    assert!(!absent().await.unwrap());
}
