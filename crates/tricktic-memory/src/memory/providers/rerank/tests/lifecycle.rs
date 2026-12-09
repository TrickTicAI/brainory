use super::{fixture::*, *};
use memory_protocol::memory::jobs::Purpose;

#[tokio::test]
async fn family_archive_preserves_collections_and_mode_only_changes_keep_training() {
    let mut f = Fixture::new().await;
    let (export, artifact) = f.promoted().await;
    let page = f
        .service
        .export_page(&f.scope, &f.fence, None)
        .await
        .unwrap();
    let collections = page["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["collection"].as_str().unwrap())
        .collect::<std::collections::BTreeSet<_>>();
    assert!(collections.contains("training_exports"));
    assert!(collections.contains("artifacts"));
    assert!(collections.contains("evaluations"));
    assert!(collections.contains("serving"));
    let cursor = serde_json::from_value(page["next_cursor"].clone()).unwrap();
    assert_eq!(
        f.service
            .export_page(&f.scope, &f.fence, Some(cursor))
            .await
            .unwrap()["records"],
        json!([])
    );
    sqlx::query("UPDATE memory_item_store_state SET mode='off',policy_epochs=ARRAY[2,2,2] WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    f.fence.mode = memory_protocol::memory::Mode::Off;
    f.fence.policy_epochs = vec![2, 2, 2];
    assert!(f.rank(Purpose::Recall).await.is_err());
    assert_eq!(
        f.call(
            "GET",
            &format!("/training-exports/{export}"),
            0,
            Value::Null
        )
        .await
        .status,
        200
    );
    let state: String = sqlx::query_scalar("SELECT state FROM memory_rerank_artifacts WHERE id=$1")
        .bind(artifact)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(state, "ready");
    sqlx::query("UPDATE memory_item_store_state SET permission_revision=2 WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    f.fence.permission_revision = 2;
    assert_eq!(
        f.call(
            "GET",
            &format!("/training-exports/{export}"),
            0,
            Value::Null
        )
        .await
        .status,
        404
    );
    let state: String = sqlx::query_scalar("SELECT state FROM memory_rerank_artifacts WHERE id=$1")
        .bind(artifact)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(state, "quarantined");
}
#[tokio::test]
async fn caller_supplied_text_and_restricted_training_sources_cannot_egress() {
    use std::sync::atomic::Ordering;
    let mut f = Fixture::with_internal_training().await;
    f.promoted().await;
    let mut a = f
        .service
        .store
        .access(&f.scope, &f.fence, "recall", false)
        .await
        .unwrap();
    let (_, refs) = source::hydrate(
        &mut a,
        &f.records[0].id,
        &Selection {
            workspace_id: None,
            observation_id: None,
        },
    )
    .await
    .unwrap();
    a.commit().await.unwrap();
    let reference = Reference {
        scope: f.scope.clone(),
        fence: f.fence.clone(),
        purpose: Purpose::Recall,
        workspace_id: None,
        observation_id: None,
        egress_revision: 0,
        sources: refs,
    };
    let result=f.service.providers.rerank_call(&reference,Uuid::new_v4(),Surface::Rerank,1,
        &json!({"query":"Synthetic","documents":[{"id":f.records[0].id,"text":"Unowned body"}]})).await;
    assert!(matches!(result, Err(Error::Denied)));
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 0);
    // A narrower, authentic grant may recall surviving normal candidates but
    // cannot use a learned model whose training export included internal data.
    sqlx::query("UPDATE memory_facade_grants SET sensitivities=ARRAY['normal'],revision=2 WHERE binding_id=$1 AND actor_id=$2")
        .bind(f.scope.binding_id).bind(f.scope.actor_id).execute(&f.pool).await.unwrap();
    f.scope.grant_revision = 2;
    f.scope.sensitivities = vec!["normal".into()];
    assert_eq!(
        f.service
            .rank(
                &f.scope,
                &f.fence,
                &memory_protocol::memory::retrieval::Recall {
                    query: "Synthetic".into(),
                    ..Default::default()
                },
                &[(f.records[0].id.clone(), 1)],
                Purpose::Recall
            )
            .await
            .unwrap()
            .report["active"],
        "memory.rerank"
    );
    assert_eq!(f.fake.learned.load(Ordering::SeqCst), 0);
}
