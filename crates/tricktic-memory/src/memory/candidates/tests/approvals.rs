use super::*;
async fn approved(f: &Fixture, ids: Vec<String>) -> Uuid {
    let r = f
        .store
        .request_promotion(&f.scope, &f.fence, "request", ids, 900)
        .await
        .unwrap();
    let id = r["request_id"].as_str().unwrap().parse().unwrap();
    f.store
        .decide_promotion(
            &f.scope,
            &f.fence,
            id,
            "approve",
            1,
            r["digest"].as_str().unwrap(),
            "approve",
        )
        .await
        .unwrap();
    id
}
#[tokio::test]
async fn batch_is_atomic_and_execution_replays_once() {
    let f = empty_fixture().await;
    let a = create(&f, "a", proposal(&f)).await;
    let b = create(&f, "b", proposal(&f)).await;
    let id = approved(&f, vec![a, b]).await;
    let first = f
        .store
        .execute_promotion(&f.scope, &f.fence, id, "execute")
        .await
        .unwrap();
    assert_eq!(first["results"].as_array().unwrap().len(), 2);
    assert_eq!(
        first,
        f.store
            .execute_promotion(&f.scope, &f.fence, id, "execute")
            .await
            .unwrap()
    );
    assert_eq!(
        f.store
            .execute_promotion(&f.scope, &f.fence, id, "different")
            .await
            .unwrap_err(),
        Error::Conflict
    );
}
#[tokio::test]
async fn partial_failure_rolls_back_the_entire_batch() {
    let f = fixture().await;
    let mut p = proposal(&f);
    p.target = Some(Target {
        id: f.record.id.clone(),
        revision: 1,
    });
    let a = create(&f, "a", p.clone()).await;
    let b = create(&f, "b", p).await;
    let id = approved(&f, vec![a.clone(), b.clone()]).await;
    assert_eq!(
        f.store
            .execute_promotion(&f.scope, &f.fence, id, "execute")
            .await
            .unwrap_err(),
        Error::Conflict
    );
    assert_eq!(
        f.store
            .candidate_detail(&f.scope, &f.fence, &a)
            .await
            .unwrap()
            .status,
        "pending"
    );
    assert_eq!(
        f.store
            .candidate_detail(&f.scope, &f.fence, &b)
            .await
            .unwrap()
            .status,
        "pending"
    );
    assert!(f
        .store
        .detail(&f.scope, &f.fence, &f.record.id)
        .await
        .unwrap()
        .successor_id
        .is_none());
}
#[tokio::test]
async fn drift_revoke_expiry_and_wrong_actor_fail_closed() {
    let f = empty_fixture().await;
    let a = create(&f, "a", proposal(&f)).await;
    let id = approved(&f, vec![a.clone()]).await;
    f.store
        .review_candidate(&f.scope, &f.fence, &a, "defer", review("defer"))
        .await
        .unwrap();
    assert_eq!(
        f.store
            .execute_promotion(&f.scope, &f.fence, id, "execute")
            .await
            .unwrap_err(),
        Error::Conflict
    );
    let status = f
        .store
        .promotion_status(&f.scope, &f.fence, id)
        .await
        .unwrap();
    f.store
        .decide_promotion(
            &f.scope,
            &f.fence,
            id,
            "revoke",
            2,
            status.digest.as_ref().unwrap(),
            "revoke",
        )
        .await
        .unwrap();
    assert_eq!(
        f.store
            .execute_promotion(&f.scope, &f.fence, id, "execute")
            .await
            .unwrap_err(),
        Error::Denied
    );
    let f = empty_fixture().await;
    let a = create(&f, "a", proposal(&f)).await;
    let id = approved(&f, vec![a]).await;
    sqlx::query(
        "UPDATE memory_write_approvals SET expires_at=now()-interval '1 second' WHERE id=$1",
    )
    .bind(id)
    .execute(&f.pool)
    .await
    .unwrap();
    assert_eq!(
        f.store
            .execute_promotion(&f.scope, &f.fence, id, "execute")
            .await
            .unwrap_err(),
        Error::Expired
    );
    let mut other = f.scope.clone();
    other.actor_id = Uuid::new_v4();
    assert_eq!(
        f.store
            .execute_promotion(&other, &f.fence, id, "execute")
            .await
            .unwrap_err(),
        Error::NotFound
    );
}

#[tokio::test]
async fn duplicate_promotion_requires_exact_assertion_and_qualifiers() {
    let f = empty_fixture().await;
    let mut accepted = f.record.clone();
    accepted.content = "Enable cache for reads and disable cache for writes.".into();
    let mut stored = version(accepted.clone());
    stored.sources[0].metadata = json!({});
    import(&f, vec![stored]).await.unwrap();
    let mut access = f
        .store
        .access(&f.scope, &f.fence, "memory.inspect", false)
        .await
        .unwrap();
    assert!(access
        .exact_duplicate_target(&accepted)
        .await
        .unwrap()
        .is_some());
    let mut contradiction = accepted.clone();
    contradiction.content = "Disable cache for reads and enable cache for writes.".into();
    assert!(access
        .duplicate_target(&contradiction)
        .await
        .unwrap()
        .is_some());
    assert!(access
        .exact_duplicate_target(&contradiction)
        .await
        .unwrap()
        .is_none());
    let mut qualifier = accepted.clone();
    qualifier.title = "Production-only cache policy".into();
    assert!(access
        .exact_duplicate_target(&qualifier)
        .await
        .unwrap()
        .is_none());
    let mut whitespace = accepted.clone();
    whitespace.content = accepted.content.replace(" and ", "\n    and ");
    assert!(access
        .exact_duplicate_target(&whitespace)
        .await
        .unwrap()
        .is_none());
    let mut bounded = accepted.clone();
    bounded.valid_until = Some("2099-01-01T00:00:00Z".into());
    assert!(access
        .exact_duplicate_target(&bounded)
        .await
        .unwrap()
        .is_none());
    let mut different_entity = accepted;
    different_entity.entity_id = Some("another-cache".into());
    assert!(access
        .duplicate_target(&different_entity)
        .await
        .unwrap()
        .is_none());
}
