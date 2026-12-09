use super::*;
use crate::memory::quality::{causal_ab::policy, Quality};

#[tokio::test]
async fn versioned_holdout_keeps_standing_and_never_calls_task_providers() {
    let f = fixture().await;
    let current = designate(&f, f.record.clone(), "Use UTC.", "timestamps").await;
    enable(&f).await;
    let quality = Quality::new(f.store.clone());
    quality
        .causal_ab_settings(&f.scope, &f.fence, Some((true, 0.5)))
        .await
        .unwrap();
    let mut q = standing_query();
    q.query_source = Some("task_start".into());
    let legacy = q.session_id.unwrap();
    sqlx::query("INSERT INTO memory_causal_ab_sessions(binding_id,actor_id,session_id,revision,enrolled,holdout) SELECT binding_id,$2,$3,revision,true,true FROM memory_causal_ab_settings WHERE binding_id=$1")
        .bind(f.scope.binding_id).bind(f.scope.actor_id).bind(legacy).execute(&f.pool).await.unwrap();
    let before = recall(&f, &q).await;
    assert!(before["items"].as_array().unwrap().is_empty());
    assert!(before["standing_brief"].is_null());
    assert!(matches!(
        quality
            .causal_ab_policy(&f.scope, &f.fence, 1, policy::STANDING)
            .await,
        Err(Error::Conflict)
    ));
    // Preserve the completed legacy report verbatim when changing the estimand.
    let end = OffsetDateTime::now_utc();
    let report = quality
        .causal_ab_day(&f.scope, &f.fence, end)
        .await
        .unwrap();
    let disabled = quality
        .causal_ab_settings(&f.scope, &f.fence, Some((false, 0.5)))
        .await
        .unwrap();
    let revision = disabled["revision"].as_i64().unwrap();
    quality
        .causal_ab_policy(&f.scope, &f.fence, revision, policy::STANDING)
        .await
        .unwrap();
    let historical: Value = sqlx::query_scalar(
        "SELECT report FROM memory_causal_ab_report_history WHERE binding_id=$1",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(historical, report);
    assert_eq!(historical["policy_version"], policy::LEGACY);
    quality
        .causal_ab_settings(&f.scope, &f.fence, Some((true, 0.5)))
        .await
        .unwrap();
    q.session_id = Some(Uuid::new_v4());
    q.standing_only = true;
    let assigned = quality
        .causal_ab_session(&f.scope, &f.fence, q.session_id.unwrap())
        .await
        .unwrap();
    assert_eq!(assigned["policy_version"], policy::STANDING);
    sqlx::query("UPDATE memory_causal_ab_sessions SET holdout=true WHERE session_id=$1")
        .bind(q.session_id)
        .execute(&f.pool)
        .await
        .unwrap();
    let event = f.retrieval.event(&f.scope, &f.fence, json!({"action":"begin","event_id":Uuid::new_v4(),"automatic":true,"standing_only":true,"expected_legs":1})).await.unwrap();
    q.composition = Some(
        serde_json::from_value(json!({"event_id":event["event_id"],"ticket":event["ticket"]}))
            .unwrap(),
    );
    let after = recall(&f, &q).await;
    assert_eq!(after["standing_brief"]["entries"][0]["id"], current.id);
    assert_eq!(after["items"].as_array().unwrap().len(), 1);
    assert!(after["items"][0].get("standing").is_some());
    assert!(after["jev_selector"].is_null());
    assert!(after["reranking"].is_null());
    let accounting: Value =
        sqlx::query_scalar("SELECT delivery_accounting FROM memory_retrieval_receipts WHERE id=$1")
            .bind(
                after["recall_id"]
                    .as_str()
                    .unwrap()
                    .parse::<Uuid>()
                    .unwrap(),
            )
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(accounting["task_items"], 0);
    assert_eq!(accounting["standing_items"], 1);
    let ack = f.retrieval.event(&f.scope, &f.fence, json!({"action":"acknowledge_output","event_id":event["event_id"],"ticket":event["ticket"]})).await.unwrap();
    assert_eq!(ack["acknowledged"], true);
    // A standing-only ticket cannot attach an unrestricted global/project leg.
    q.standing_only = false;
    assert!(matches!(
        f.retrieval
            .recall(&f.scope, &f.fence, q.clone(), true)
            .await,
        Err(Error::Denied)
    ));
    let old: String = sqlx::query_scalar(
        "SELECT policy_version FROM memory_causal_ab_sessions WHERE session_id=$1",
    )
    .bind(legacy)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(old, policy::LEGACY);
}
