//! Frozen EX-157 cases: synthetic transport proves mechanics, never efficacy.
use super::*;

#[tokio::test]
async fn paraphrase_survives_distractor_shortlist_and_receipt() {
    for (name, query_text, caveat, distractor) in [
        ("quillmere", "Quillmere catalogue service restarts withdrawn entries", "Quillmere rebooted nodes lose volatile withdrawal markers; persist tombstones before cycling nodes.", "Quillmere catalogue service restarts withdrawn entries dashboard checklist"),
        ("morrowbay", "Morrowbay queue worker restart pending jobs", "Morrowbay recycled consumers forget volatile acknowledgements; persist completion receipts before cycling consumers.", "Morrowbay queue worker restart pending jobs dashboard checklist"),
    ] {
        let (f, selector, recorded, mut config, _) = setup().await;
        let mut rows = Vec::new();
        for n in 0..12 {
            let mut r = evidence(&f, &format!("distractor-{n:02}"), &format!("{distractor} panel {n}"));
            r.title = format!("{name} irrelevant dashboard {n}");
            rows.push(version(r));
        }
        let mut target = evidence(&f, "target-caveat", caveat);
        target.title = format!("{name} volatile state caveat");
        rows.push(version(target));
        let mut irrelevant = evidence(&f, "irrelevant", &format!("{name} status board accent is purple."));
        irrelevant.title = format!("{name} irrelevant accent");
        rows.push(version(irrelevant));
        import(&f, rows).await.unwrap();
        let other = empty_fixture_with_pool(f.pool.clone()).await;
        import(&other, vec![version(evidence(&other, "foreign", caveat))]).await.unwrap();
        let mut q = query();
        q.query = query_text.into();
        q.budget.max_items = Some(8);
        let off = f.retrieval.recall(&f.scope, &f.fence, q.clone(), true).await.unwrap();
        assert!(!off["memory_item_ids"].as_array().unwrap().contains(&json!("target-caveat")));
        config.max_candidates = 8;
        selector.configure(&f.scope, &f.fence, 0, config).await.unwrap();
        let on = f.retrieval.recall(&f.scope, &f.fence, q, true).await.unwrap();
        let seen = recorded.seen.lock().unwrap().clone();
        assert!(seen.contains(&"target-caveat".into()), "{name}: {seen:?} {}", on["jev_selector"]);
        assert_eq!(seen.len(), 8);
        assert!(!seen.contains(&"foreign".into()));
        let delivered = on["memory_item_ids"].as_array().unwrap();
        assert!(delivered.contains(&json!("target-caveat")));
        assert!(!delivered.contains(&json!("irrelevant")));
        assert!(!delivered.contains(&json!("foreign")));
        // Unseen candidates retain legacy behavior. Only offered, confidently
        // excluded distractors can be withheld by the bounded selector.
        for id in seen.iter().filter(|id| id.starts_with("distractor-")) {
            assert!(!delivered.contains(&json!(id)));
        }
        assert!(delivered.len() <= 8);
        let receipt: Uuid = serde_json::from_value(on["recall_id"].clone()).unwrap();
        let retained: Value = sqlx::query_scalar("SELECT snapshot->'jev_selector' FROM memory_retrieval_receipts WHERE id=$1").bind(receipt).fetch_one(&f.pool).await.unwrap();
        let contribution = retained["contributions"].as_array().unwrap().iter().find(|v| v["id"] == "target-caveat").unwrap();
        assert_eq!(contribution["delivered"], true);
        assert!(!contribution["citation_ids"].as_array().unwrap().is_empty());
        assert_eq!(recorded.calls.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn contradicted_current_guidance_is_withheld_without_erasing_history() {
    let (f, selector, recorded, config, _) = setup().await;
    let r = evidence(
        &f,
        "stale-retention",
        "Synthetic release deployment investigation retains logs thirty days.",
    );
    import(&f, vec![version(r)]).await.unwrap();
    // Disposable typed maintenance state, identical to staleness-signal output.
    sqlx::query("INSERT INTO memory_maintenance_evidence(id,binding_id,item_id,item_revision,action,evidence) VALUES($1,$2,'stale-retention',1,'contradicted','{}')")
        .bind(Uuid::new_v4()).bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    let off = f
        .retrieval
        .recall(&f.scope, &f.fence, task(), false)
        .await
        .unwrap();
    assert_eq!(off["memory_item_ids"], json!([]));
    selector
        .configure(&f.scope, &f.fence, 0, config)
        .await
        .unwrap();
    let on = f
        .retrieval
        .recall(&f.scope, &f.fence, task(), false)
        .await
        .unwrap();
    assert_eq!(on["memory_item_ids"], json!([]));
    assert_eq!(recorded.calls.load(Ordering::SeqCst), 0);
    assert_eq!(on["jev_selector"]["missingness"]["withheld_safety"], 1);
    let mut historical = task();
    historical.as_of = Some(
        time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap(),
    );
    let history = f
        .retrieval
        .recall(&f.scope, &f.fence, historical, false)
        .await
        .unwrap();
    assert_eq!(history["memory_item_ids"], json!(["stale-retention"]));
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_item_versions WHERE binding_id=$1 AND id='stale-retention'",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(count, 1);
}
