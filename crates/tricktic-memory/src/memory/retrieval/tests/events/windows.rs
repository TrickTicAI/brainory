use super::*;

#[tokio::test]
async fn frozen_window_does_not_borrow_later_completion() {
    let f = empty_fixture().await;
    let g = leg(&f, true, Uuid::new_v4()).await;
    let c = begin(&f, Uuid::new_v4()).await;
    let p = request(&c, Uuid::new_v4());
    let q = request(&c, Uuid::new_v4());
    receipt(&f, &f.scope, &p, false).await;
    let observation = f
        .retrieval
        .observe_start(&g, &f.fence, &q, true, TASK_START_MS)
        .await
        .unwrap();
    receipt(&f, &g, &q, false).await;
    f.retrieval
        .observe_end(observation, &Ok(json!({})), &json!({}))
        .await;
    acknowledge(&f, &c).await.unwrap();
    sqlx::query("UPDATE memory_recall_events SET created_at='2026-10-31 01:00Z',acknowledged_at='2026-11-01 00:01Z' WHERE id=$1").bind(c.event_id).execute(&f.pool).await.unwrap();
    sqlx::query(
        "UPDATE memory_recall_event_legs SET created_at='2026-10-31 01:00Z' WHERE event_id=$1",
    )
    .bind(c.event_id)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE memory_recall_observations SET created_at='2026-10-31 01:00Z',finished_at='2026-11-01 00:01Z' WHERE id=$1").bind(observation).execute(&f.pool).await.unwrap();
    sqlx::query("UPDATE memory_retrieval_receipts SET created_at='2026-10-31 01:00Z' WHERE composition_id=$1").bind(c.event_id).execute(&f.pool).await.unwrap();
    let h: Value = sqlx::query_scalar("SELECT memory_recall_event_health($1,'2026-11-01 00:00Z')")
        .bind(f.scope.binding_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(h["composed_unfinished"], 1);
    assert_eq!(h["output_acknowledged"], 0);
}
