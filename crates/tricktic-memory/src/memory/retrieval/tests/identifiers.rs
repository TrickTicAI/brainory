use super::*;

#[tokio::test]
async fn identifier_keys_match_sql_and_filter_before_budgets() {
    let f = empty_fixture().await;
    for body in [
        "EX-ALPHA-17 EX-BETA-18 EXUSE-40-IDENTIFIER-SCOPED-RETRIEVAL ADR-129 PR 0086 #86",
        "crates/db/src/memory.rs:40 project Metrix Example Project host build-server",
        "./src/Case.rs project `quasar` host workstation-wsl repo configuration",
    ] {
        let sql: Vec<String> = sqlx::query_scalar("SELECT memory_extract_identifiers($1)")
            .bind(body)
            .fetch_one(&f.pool)
            .await
            .unwrap();
        assert_eq!(
            sql,
            crate::memory::retrieval::identifiers::extract_memory_identifiers(body)
        );
    }
    let mut versions = Vec::new();
    for n in 0..130 {
        let mut record = f.record.clone();
        record.id = format!("item-{n:03}");
        record.lineage_id = Uuid::new_v4();
        record.title = if n == 129 {
            "EX-ALPHA-17".into()
        } else {
            format!("RS-VOICE-{n} voice implementation rollout")
        };
        record.summary = "voice implementation".into();
        record.content = "voice implementation rollout".into();
        let mut v = version(record);
        v.sources[0].id = format!("source-{n}");
        versions.push(v);
    }
    // Fixture pages are deliberately bounded.
    for page in versions.chunks(100) {
        import(&f, page.to_vec()).await.unwrap();
    }
    let q = Recall {
        query: "EX-ALPHA-17 voice implementation rollout".into(),
        budget: Budget {
            max_items: Some(1),
            ..Default::default()
        },
        relevance_threshold: Some(1.0),
        ..Default::default()
    };
    let value = f
        .retrieval
        .recall(&f.scope, &f.fence, q.clone(), false)
        .await
        .unwrap();
    assert_eq!(value["memory_item_ids"], json!(["item-129"]));
    assert_eq!(value["items"][0]["relevance_score"], 1.0);
    let cached = f
        .retrieval
        .recall(&f.scope, &f.fence, q, false)
        .await
        .unwrap();
    assert_eq!(cached["cache_hit"], true);
    assert_eq!(cached["memory_item_ids"], json!(["item-129"]));
    let keys: Vec<String> = sqlx::query_scalar(
        "SELECT identifiers FROM memory_item_versions WHERE tenant_id=$1 AND id='item-129'",
    )
    .bind(f.scope.tenant_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(keys, ["unit:EX-ALPHA-17"]);
}
