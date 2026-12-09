use super::*;
#[tokio::test]
async fn owner_selected_document_remains_untrusted_and_review_required() {
    let f = fixture().await;
    let mut p = proposal(&f);
    p.sources[0].source_type = "external".into();
    p.sources[0].metadata =
        serde_json::json!({"document_ingest":{"review_policy":"owner_required"}});
    let id = create(&f, "document-owner-review", p).await;
    let candidate = f
        .store
        .candidate_detail(&f.scope, &f.fence, &id)
        .await
        .unwrap();
    assert!(candidate.owner_required);
    assert_eq!(candidate.proposal.record.trust_tier, "derived_untrusted");
    assert_eq!(candidate.proposal.record.source_authority, "external");
    assert_eq!(
        candidate.proposal.sources[0].trust_tier,
        "derived_untrusted"
    );
}
#[tokio::test]
async fn create_review_replay_and_immutable_correction() {
    let f = fixture().await;
    let mut p = proposal(&f);
    p.target = Some(Target {
        id: f.record.id.clone(),
        revision: 1,
    });
    p.record.content = "Corrected evidence".into();
    let id = create(&f, "proposal", p.clone()).await;
    assert_eq!(create(&f, "proposal", p).await, id);
    let c = f
        .store
        .candidate_detail(&f.scope, &f.fence, &id)
        .await
        .unwrap();
    assert!(c.owner_required);
    let receipt = f
        .store
        .review_candidate(&f.scope, &f.fence, &id, "promote", review("promote"))
        .await
        .unwrap();
    assert_eq!(
        receipt,
        f.store
            .review_candidate(&f.scope, &f.fence, &id, "promote", review("promote"))
            .await
            .unwrap()
    );
    let before = f
        .store
        .detail(&f.scope, &f.fence, &f.record.id)
        .await
        .unwrap();
    assert_eq!(before.record.content, f.record.content);
    let after = f
        .store
        .detail(
            &f.scope,
            &f.fence,
            receipt["memory_item_id"].as_str().unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(after.record.content, "Corrected evidence");
    assert_eq!(after.record.predecessor_id, Some(f.record.id));
    assert!(
        sqlx::query("UPDATE memory_write_reviews SET payload='{}' WHERE candidate_id=$1")
            .bind(&id)
            .execute(&f.pool)
            .await
            .is_err()
    );
}
#[tokio::test]
async fn competing_corrections_have_one_winner() {
    let f = fixture().await;
    let mut p = proposal(&f);
    p.target = Some(Target {
        id: f.record.id.clone(),
        revision: 1,
    });
    let a = create(&f, "a", p.clone()).await;
    let b = create(&f, "b", p).await;
    let (one, two) = tokio::join!(
        f.store
            .review_candidate(&f.scope, &f.fence, &a, "one", review("promote")),
        f.store
            .review_candidate(&f.scope, &f.fence, &b, "two", review("promote"))
    );
    assert_eq!(usize::from(one.is_ok()) + usize::from(two.is_ok()), 1);
    assert_eq!(
        one.err().unwrap_or_else(|| two.unwrap_err()),
        Error::Conflict
    );
}
#[tokio::test]
async fn defer_reject_and_merge_keep_review_history() {
    let f = fixture().await;
    let id = create(&f, "new", proposal(&f)).await;
    f.store
        .review_candidate(&f.scope, &f.fence, &id, "defer", review("defer"))
        .await
        .unwrap();
    let mut r = review("reject");
    r.expected_revision = 2;
    f.store
        .review_candidate(&f.scope, &f.fence, &id, "reject", r)
        .await
        .unwrap();
    assert_eq!(
        f.store
            .review_candidate(&f.scope, &f.fence, &id, "promote", review("promote"))
            .await
            .unwrap_err(),
        Error::Conflict
    );
    let id = create(&f, "merge-new", proposal(&f)).await;
    let mut r = review("merge");
    r.merge_target = Some(Target {
        id: f.record.id.clone(),
        revision: 1,
    });
    f.store
        .review_candidate(&f.scope, &f.fence, &id, "merge", r)
        .await
        .unwrap();
    assert_eq!(
        f.store
            .detail(&f.scope, &f.fence, &f.record.id)
            .await
            .unwrap()
            .record,
        f.record
    );
}
