use super::*;

#[tokio::test]
async fn project_rulebook_only_on_enabled_task_boundaries_and_scoped_lookup() {
    let mut f = empty_fixture().await;
    let mut rule = f.record.clone();
    rule.id = "mem_rulebook01".into();
    rule.lineage_id = Uuid::new_v4();
    rule.title = "Session hooks".into();
    rule.summary = "Preserve the source marker.".into();
    rule.content = rule.summary.clone();
    rule.tags = json!(["owner-correction"]);
    import(&f, vec![version(f.record.clone()), version(rule.clone())])
        .await
        .unwrap();
    races::provider(&mut f, false, false).await;
    let task = Recall {
        query: "unrelated task".into(),
        ..query()
    };
    let off = f
        .retrieval
        .recall(&f.scope, &f.fence, task.clone(), true)
        .await
        .unwrap();
    assert!(off.get("project_rulebook").is_none());
    sqlx::query(
        "UPDATE memory_item_store_state SET project_rulebook_enabled=true WHERE binding_id=$1",
    )
    .bind(f.scope.binding_id)
    .execute(&f.pool)
    .await
    .unwrap();
    let on = f
        .retrieval
        .recall(&f.scope, &f.fence, task.clone(), true)
        .await
        .unwrap();
    assert_eq!(on["project_rulebook"]["total"], 1);
    assert!(on["project_rulebook"]["text"]
        .as_str()
        .unwrap()
        .contains(&rule.content));
    assert_eq!(off["memory_item_ids"], on["memory_item_ids"]);
    let page = f
        .retrieval
        .recall(
            &f.scope,
            &f.fence,
            Recall {
                query: "session hooks".into(),
                theme: Some("project rulebook".into()),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    assert_eq!(page["memory_item_ids"], json!([rule.id]));
    let skipped = f
        .retrieval
        .recall(
            &f.scope,
            &f.fence,
            Recall {
                standing_only: true,
                ..task.clone()
            },
            true,
        )
        .await
        .unwrap();
    assert!(skipped.get("project_rulebook").is_none());

    // A failed rule read must still serve the lookup obtained from the database.
    let fallback = rulebook::FAIL_READ
        .scope((), f.retrieval.recall(&f.scope, &f.fence, task, true))
        .await
        .unwrap();
    assert!(fallback.get("project_rulebook").is_none());
    assert_eq!(fallback["memory_item_ids"], off["memory_item_ids"]);
}
