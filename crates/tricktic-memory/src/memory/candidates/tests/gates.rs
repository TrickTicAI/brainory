use super::*;
use crate::memory::store::items::{family::Selector, Confirmation};
#[tokio::test]
async fn erased_target_revokes_pending_batch_and_scrubs_copies() {
    let f = fixture().await;
    let mut p = proposal(&f);
    p.target = Some(Target {
        id: f.record.id.clone(),
        revision: 1,
    });
    let id = create(&f, "new", p).await;
    let r = f
        .store
        .request_promotion(&f.scope, &f.fence, "request", vec![id.clone()], 900)
        .await
        .unwrap();
    let approval = r["request_id"].as_str().unwrap().parse().unwrap();
    f.store
        .decide_promotion(
            &f.scope,
            &f.fence,
            approval,
            "approve",
            1,
            r["digest"].as_str().unwrap(),
            "approve",
        )
        .await
        .unwrap();
    let selector = Selector::Item {
        id: f.record.id.clone(),
    };
    let preview = f
        .store
        .preview_erasure(&f.scope, &f.fence, selector.clone())
        .await
        .unwrap();
    let job = Uuid::new_v4();
    f.store
        .fence(
            &f.scope,
            &f.fence,
            selector,
            Confirmation {
                preview_id: preview.id,
                digest: preview.digest,
            },
            job,
            1,
        )
        .await
        .unwrap();
    let mut fresh = f.fence.clone();
    fresh.deletion_watermark = 1;
    assert_eq!(
        f.store
            .candidate_detail(&f.scope, &fresh, &id)
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        f.store
            .execute_promotion(&f.scope, &fresh, approval, "execute")
            .await
            .unwrap_err(),
        Error::Conflict
    );
    assert!(f
        .store
        .verify_write_absent(&f.scope, &fresh, job)
        .await
        .unwrap());
    let copies:i64=sqlx::query_scalar("SELECT count(*) FROM memory_write_approvals WHERE id=$1 AND (payload IS NOT NULL OR digest IS NOT NULL)").bind(approval).fetch_one(&f.pool).await.unwrap();
    assert_eq!(copies, 0);
}
#[tokio::test]
async fn ordinary_owner_review_is_authorized_while_learning_is_off() {
    let mut f = empty_fixture().await;
    sqlx::query("UPDATE memory_item_store_state SET mode='off',policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.mode = Mode::Off;
    f.fence.policy_epochs = vec![2, 1, 1];
    let id = create(&f, "new", proposal(&f)).await;
    f.store
        .review_candidate(&f.scope, &f.fence, &id, "promote", review("promote"))
        .await
        .unwrap();
}
#[tokio::test]
async fn scope_expansion_requires_fresh_preview_and_is_erased_with_materialization() {
    let (f, _, _) = super::agents::agent_fixture().await;
    let id = create(&f, "new", proposal(&f)).await;
    let target = Applicability::Project {
        repository_id: f.scope.repository_id.unwrap(),
    };
    let mut r = review("promote");
    r.applicability = Some(target.clone());
    assert_eq!(
        f.store
            .review_candidate(&f.scope, &f.fence, &id, "bad", r.clone())
            .await
            .unwrap_err(),
        Error::Denied
    );
    let preview = f
        .store
        .preview_candidate_applicability(&f.scope, &f.fence, &id, target)
        .await
        .unwrap();
    r.applicability_confirmation = Some(Confirmation {
        preview_id: preview.id,
        digest: preview.digest,
    });
    let result = f
        .store
        .review_candidate(&f.scope, &f.fence, &id, "good", r)
        .await
        .unwrap();
    let item = result["memory_item_id"].as_str().unwrap();
    assert!(matches!(
        f.store
            .detail(&f.scope, &f.fence, item)
            .await
            .unwrap()
            .record
            .applicability,
        Applicability::Project { .. }
    ));
    let preview = f
        .store
        .preview_candidate_erasure(&f.scope, &f.fence, &id)
        .await
        .unwrap();
    let job = Uuid::new_v4();
    f.store
        .fence_candidate(
            &f.scope,
            &f.fence,
            &id,
            Confirmation {
                preview_id: preview.id,
                digest: preview.digest,
            },
            job,
            1,
        )
        .await
        .unwrap();
    let mut fence = f.fence.clone();
    fence.deletion_watermark = 1;
    assert_eq!(
        f.store.detail(&f.scope, &fence, item).await.unwrap_err(),
        Error::NotFound
    );
    f.store
        .erase_batch(&f.scope, &fence, job, 200)
        .await
        .unwrap();
    assert!(f
        .store
        .verify_write_absent(&f.scope, &fence, job)
        .await
        .unwrap());
}
#[tokio::test]
async fn erasure_racing_correction_fences_every_committed_successor() {
    let f = fixture().await;
    let mut p = proposal(&f);
    p.target = Some(Target {
        id: f.record.id.clone(),
        revision: 1,
    });
    let id = create(&f, "new", p).await;
    let selector = Selector::Item {
        id: f.record.id.clone(),
    };
    let preview = f
        .store
        .preview_erasure(&f.scope, &f.fence, selector.clone())
        .await
        .unwrap();
    let job = Uuid::new_v4();
    let (erase, correction) = tokio::join!(
        f.store.fence(
            &f.scope,
            &f.fence,
            selector,
            Confirmation {
                preview_id: preview.id,
                digest: preview.digest
            },
            job,
            1
        ),
        f.store
            .review_candidate(&f.scope, &f.fence, &id, "promote", review("promote"))
    );
    assert!(erase.is_ok() || correction.is_ok());
    assert!(!(erase.is_ok() && correction.is_ok()));
    if let Err(error) = erase {
        assert_eq!(error, Error::Conflict);
    } else {
        let mut fresh = f.fence.clone();
        fresh.deletion_watermark = 1;
        assert_eq!(
            f.store
                .candidate_detail(&f.scope, &fresh, &id)
                .await
                .unwrap_err(),
            Error::NotFound
        );
    }
}
#[tokio::test]
async fn transactional_deadline_and_revoked_grant_fail_at_commit() {
    let f = fixture().await;
    let mut a = f
        .store
        .access(&f.scope, &f.fence, "memory.manage_content", true)
        .await
        .unwrap();
    a.constrain_deadline(OffsetDateTime::now_utc() - time::Duration::seconds(1));
    assert_eq!(a.commit().await.unwrap_err(), Error::Expired);
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=now() WHERE id=$1")
        .bind(f.grant)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        f.store
            .create_candidate(&f.scope, &f.fence, "revoked", proposal(&f))
            .await
            .unwrap_err(),
        Error::NotFound
    );
}
#[tokio::test]
async fn family_export_retains_review_delegation_and_receipt_evidence() {
    let f = empty_fixture().await;
    let id = create(&f, "new", proposal(&f)).await;
    let requested = f
        .store
        .request_promotion(&f.scope, &f.fence, "request", vec![id.clone()], 900)
        .await
        .unwrap();
    let request = requested["request_id"].as_str().unwrap().parse().unwrap();
    f.store
        .decide_promotion(
            &f.scope,
            &f.fence,
            request,
            "approve",
            1,
            requested["digest"].as_str().unwrap(),
            "approve",
        )
        .await
        .unwrap();
    let snapshot = f
        .store
        .enumerate(&f.scope, &f.fence)
        .await
        .unwrap()
        .snapshot_revision;
    let page = f
        .store
        .export_write_page(&f.scope, &f.fence, snapshot, None, 50)
        .await
        .unwrap();
    assert_eq!(page["items"][0]["approvals"][0]["state"], "approved");
    assert!(page["items"][0]["approvals"][0]["credential_id"].is_string());
    assert!(page["items"][0]["receipts"].as_array().unwrap().len() >= 3);
    let preview = f
        .store
        .preview_candidate_erasure(&f.scope, &f.fence, &id)
        .await
        .unwrap();
    let job = Uuid::new_v4();
    f.store
        .fence_candidate(
            &f.scope,
            &f.fence,
            &id,
            Confirmation {
                preview_id: preview.id,
                digest: preview.digest,
            },
            job,
            1,
        )
        .await
        .unwrap();
    let mut fence = f.fence.clone();
    fence.deletion_watermark = 1;
    f.store
        .fence_candidate(
            &f.scope,
            &fence,
            &id,
            Confirmation {
                preview_id: preview.id,
                digest: preview.digest,
            },
            job,
            1,
        )
        .await
        .unwrap();
    assert!(f
        .store
        .verify_write_absent(&f.scope, &fence, job)
        .await
        .unwrap());
}
