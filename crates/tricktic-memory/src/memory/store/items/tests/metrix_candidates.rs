use super::*;
use crate::memory::{
    candidates::{Candidate, Proposal},
    store::items::metrix::{
        candidates::{Group, Manifest, Receipt, Review, VERSION},
        stable_id,
    },
};
use sha2::{Digest, Sha256};

async fn setup(status: &str, archived: bool) -> (Fixture, Manifest, String) {
    let (f, items, raw) = super::metrix::setup().await;
    f.store
        .begin_metrix_import(&f.scope, &f.fence, &items)
        .await
        .unwrap();
    f.store
        .import_metrix_group(&f.scope, &f.fence, &items, &raw)
        .await
        .unwrap();
    f.store
        .finish_metrix_import(&f.scope, &f.fence, &items)
        .await
        .unwrap();
    let candidate_id = format!("candidate-{}", f.scope.tenant_id);
    let id = candidate_id.as_str();
    let review_id = format!("review-{}", f.scope.tenant_id);
    let owner = &f.scope.upstream_owner_id;
    let mut r = f.record.clone();
    r.id = format!("mem_{}", stable_id("candidate_item", owner, id));
    r.lineage_id = stable_id("candidate", owner, id);
    r.originating_candidate_id = Some(id.into());
    r.lineage_parents = vec![f.record.lineage_id];
    if status == "deleted" {
        r.status = "deleted".into();
        r.deleted_at = Some("2026-01-01T00:00:00Z".into());
    }
    r.extensions.insert("metrix_candidate".into(),serde_json::json!({"id":id,"owner_id":owner,"status":status,
        "scope_type":r.scope_type,"scope_id":r.scope_id,"proposed_by_actor_type":r.created_by_actor_type,
        "proposed_by_actor_id":r.created_by_actor_id,"judge_rationale":"Original private rationale",
        "archived_at":if archived {Some("2026-01-01T00:00:00Z")}else{None}}));
    let result_id = (!matches!(status, "pending" | "deferred")).then(|| f.record.id.clone());
    let decision = if result_id.is_some() {
        "promoted"
    } else {
        "deferred"
    };
    let c = Candidate {
        id: id.into(),
        revision: 1,
        status: status.into(),
        owner_required: true,
        result_id: result_id.clone(),
        proposal: Proposal {
            record: r,
            sources: vec![],
            target: None,
            admission_id: None,
            forget: false,
        },
    };
    let review = Review {
        id: stable_id("review", owner, &review_id),
        actor_id: stable_id("actor", owner, &format!("user:{owner}")),
        action: decision.into(),
        created_at: timestamp("2026-01-01T00:00:00Z").unwrap(),
        payload: serde_json::json!({"metrix_source_sha256":"e".repeat(64),"metrix_review":{"id":review_id,
            "owner_id":owner,"memory_candidate_id":id,"memory_item_id":result_id,"reviewer_actor_type":"user",
            "reviewer_actor_id":owner,"decision":decision,"created_at":"2026-01-01T00:00:00Z",
            "notes":"Original private notes","metadata_json":{"source":"fixture"}}}),
    };
    let group = Group {
        candidate: c,
        reviews: vec![review],
    };
    let raw = serde_json::to_string(&group).unwrap();
    let plan = Manifest {
        contract_version: VERSION.into(),
        source_head: items.source_head,
        source_manifest_sha256: items.source_manifest_sha256,
        snapshot_id: items.snapshot_id,
        mapping: items.mapping,
        production_ready: false,
        groups: vec![Receipt {
            candidate_id: id.into(),
            lineage_id: group.candidate.proposal.record.lineage_id,
            reviews: 1,
            sha256: hex::encode(Sha256::digest(raw.as_bytes())),
        }],
    };
    (f, plan, raw)
}
async fn import(f: &Fixture, plan: &Manifest, raw: &str) {
    f.store
        .begin_metrix_candidates(&f.scope, &f.fence, plan)
        .await
        .unwrap();
    f.store
        .import_metrix_candidate(&f.scope, &f.fence, plan, raw)
        .await
        .unwrap();
    f.store
        .finish_metrix_candidates(&f.scope, &f.fence, plan)
        .await
        .unwrap();
}
#[tokio::test]
async fn resume_keeps_review_identity_and_creates_no_active_credential() {
    let (f, plan, raw) = setup("promoted", false).await;
    import(&f, &plan, &raw).await;
    import(&f, &plan, &raw).await;
    let body = f
        .store
        .candidate_view(&f.scope, &f.fence, &plan.groups[0].candidate_id)
        .await
        .unwrap();
    assert_eq!(
        body["candidate"]["judge_rationale"],
        "Original private rationale"
    );
    assert_eq!(
        body["reviews"][0]["id"],
        format!("review-{}", f.scope.tenant_id)
    );
    assert_eq!(body["reviews"][0]["notes"], "Original private notes");
    assert_eq!(
        body["reviews"][0]["reviewer_actor_id"],
        f.scope.upstream_owner_id
    );
    let count:i64=sqlx::query_scalar("SELECT count(*) FROM memory_write_candidates c JOIN memory_facade_grants g ON c.credential_id=g.credential_id OR c.actor_id=g.actor_id WHERE c.binding_id=$1")
        .bind(f.scope.binding_id).fetch_one(&f.store.pool).await.unwrap();
    assert_eq!(count, 0);
}
#[tokio::test]
async fn rejects_mixed_snapshot_changed_bytes_and_review_owner() {
    let (f, mut plan, raw) = setup("pending", false).await;
    let snapshot = plan.snapshot_id;
    plan.snapshot_id = Uuid::new_v4();
    assert_eq!(
        f.store
            .begin_metrix_candidates(&f.scope, &f.fence, &plan)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    plan.snapshot_id = snapshot;
    f.store
        .begin_metrix_candidates(&f.scope, &f.fence, &plan)
        .await
        .unwrap();
    assert_eq!(
        f.store
            .import_metrix_candidate(&f.scope, &f.fence, &plan, &(raw.clone() + " "))
            .await
            .unwrap_err(),
        Error::Invalid
    );
    let mut group: Group = serde_json::from_str(&raw).unwrap();
    group.reviews[0].payload["metrix_review"]["owner_id"] = serde_json::json!("another-owner");
    let raw = serde_json::to_string(&group).unwrap();
    plan.groups[0].sha256 = hex::encode(Sha256::digest(raw.as_bytes()));
    // Even before persistence, validate source ownership under the exact new plan.
    sqlx::query("UPDATE memory_metrix_candidate_imports SET manifest=$2 WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .bind(serde_json::to_value(&plan).unwrap())
        .execute(&f.store.pool)
        .await
        .unwrap();
    assert_eq!(
        f.store
            .import_metrix_candidate(&f.scope, &f.fence, &plan, &raw)
            .await
            .unwrap_err(),
        Error::Invalid
    );
}
#[tokio::test]
async fn deleted_and_archived_candidates_cannot_be_reviewed_back_to_pending() {
    for (status, archived) in [("deleted", false), ("pending", true)] {
        let (f, plan, raw) = setup(status, archived).await;
        import(&f, &plan, &raw).await;
        let review = crate::memory::candidates::Review {
            expected_revision: 1,
            action: "defer".into(),
            merge_target: None,
            applicability: None,
            applicability_confirmation: None,
        };
        assert_eq!(
            f.store
                .review_candidate(
                    &f.scope,
                    &f.fence,
                    &plan.groups[0].candidate_id,
                    "review",
                    review
                )
                .await
                .unwrap_err(),
            Error::Conflict
        );
    }
}
#[tokio::test]
async fn target_review_invalidates_old_import_completion() {
    let (f, plan, raw) = setup("pending", false).await;
    import(&f, &plan, &raw).await;
    let review = crate::memory::candidates::Review {
        expected_revision: 1,
        action: "reject".into(),
        merge_target: None,
        applicability: None,
        applicability_confirmation: None,
    };
    f.store
        .review_candidate(
            &f.scope,
            &f.fence,
            &plan.groups[0].candidate_id,
            "review",
            review,
        )
        .await
        .unwrap();
    assert_eq!(
        f.store
            .finish_metrix_candidates(&f.scope, &f.fence, &plan)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    assert_eq!(
        f.store
            .import_metrix_candidate(&f.scope, &f.fence, &plan, &raw)
            .await
            .unwrap_err(),
        Error::Conflict
    );
}
#[tokio::test]
async fn candidate_erasure_closes_result_lineage_and_invalidates_import_receipts() {
    let (mut f, plan, raw) = setup("promoted", false).await;
    import(&f, &plan, &raw).await;
    let preview = f
        .store
        .preview_candidate_erasure(&f.scope, &f.fence, &plan.groups[0].candidate_id)
        .await
        .unwrap();
    let job = Uuid::new_v4();
    f.store
        .fence_candidate(
            &f.scope,
            &f.fence,
            &plan.groups[0].candidate_id,
            Confirmation {
                preview_id: preview.id,
                digest: preview.digest,
            },
            job,
            1,
        )
        .await
        .unwrap();
    f.fence.deletion_watermark = 1;
    assert!(f
        .store
        .verify_write_absent(&f.scope, &f.fence, job)
        .await
        .unwrap());
    f.store
        .erase_batch(&f.scope, &f.fence, job, 100)
        .await
        .unwrap();
    assert!(f
        .store
        .verify_absent(&f.scope, &f.fence, job)
        .await
        .unwrap());
    let invalidated:bool=sqlx::query_scalar(r#"SELECT manifest='{"invalidated":true}'::jsonb AND NOT completed FROM memory_metrix_candidate_imports WHERE binding_id=$1"#)
        .bind(f.scope.binding_id).fetch_one(&f.store.pool).await.unwrap();
    assert!(invalidated);
    assert!(f
        .store
        .begin_metrix_candidates(&f.scope, &f.fence, &plan)
        .await
        .is_err());
}
