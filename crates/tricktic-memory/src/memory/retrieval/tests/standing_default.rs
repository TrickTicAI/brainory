//! EX-162: delivery follows the account-wide default where a project has no
//! owner recall policy of its own, and that policy wins where it exists.
use super::standing::{designate, recall, standing_query};
use super::*;

async fn default(f: &Fixture, enabled: bool, max_bytes: i32) {
    sqlx::query("INSERT INTO memory_account_standing_defaults(account_id,enabled,max_bytes) SELECT account_id,$2,$3 FROM memory_facade_bindings WHERE id=$1 ON CONFLICT(account_id) DO UPDATE SET enabled=$2,max_bytes=$3,revision=memory_account_standing_defaults.revision+1")
        .bind(f.scope.binding_id).bind(enabled).bind(max_bytes).execute(&f.pool).await.unwrap();
}

async fn task(f: &Fixture) -> Value {
    let mut q = standing_query();
    q.query_source = Some("task_start".into());
    recall(f, &q).await
}

#[tokio::test]
async fn account_default_delivers_without_a_project_switch_and_project_policy_wins() {
    let f = fixture().await;
    let current = designate(&f, f.record.clone(), "Use UTC.", "timestamps").await;
    assert_eq!(task(&f).await["standing_brief"]["state"], "disabled");
    default(&f, false, 8000).await;
    assert_eq!(task(&f).await["standing_brief"]["state"], "disabled");

    // On: no per-project switch, script or environment setting is involved.
    default(&f, true, 8000).await;
    let on = task(&f).await;
    assert_eq!(on["standing_brief"]["state"], "updated", "{on}");
    assert_eq!(on["standing_brief"]["entries"][0]["id"], current.id);
    // The default carries the byte allowance: half of it, capped at 4,000.
    assert_eq!(on["standing_brief"]["budget_bytes"], 4000);
    default(&f, true, 2000).await;
    assert_eq!(task(&f).await["standing_brief"]["budget_bytes"], 1000);

    // The project's own owner policy, switched off, stays off.
    sqlx::query("UPDATE memory_item_store_state SET recall_composition_policy=$2 WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .bind(json!({"standing_enabled":false,"composition_enabled":false,"host_id":Uuid::new_v4(),"max_bytes":8000,"max_tokens":8000}))
        .execute(&f.pool).await.unwrap();
    assert_eq!(task(&f).await["standing_brief"]["state"], "disabled");
    // And switched on, it serves with its own allowance whatever the default says.
    default(&f, false, 2000).await;
    sqlx::query(
        "UPDATE memory_item_store_state SET standing_brief_enabled=true WHERE binding_id=$1",
    )
    .bind(f.scope.binding_id)
    .execute(&f.pool)
    .await
    .unwrap();
    let own = task(&f).await;
    assert_eq!(own["standing_brief"]["state"], "updated", "{own}");
    assert_eq!(own["standing_brief"]["budget_bytes"], 4000);
}
