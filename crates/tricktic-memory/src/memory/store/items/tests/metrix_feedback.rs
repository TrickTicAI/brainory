use super::*;
use crate::memory::store::items::metrix::{
    self as migration,
    feedback::{Manifest, Receipt, Row, VERSION},
};
use serde_json::json;
use sha2::{Digest, Sha256};

async fn setup() -> (Fixture, Manifest, Row) {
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
    let version = f
        .store
        .detail(&f.scope, &f.fence, &f.record.id)
        .await
        .unwrap();
    let source_id = serde_json::to_string(&["recall_é", &f.record.id]).unwrap();
    let mut incarnations: Vec<_> = version.sources.iter().map(|s| s.incarnation_id).collect();
    incarnations.sort();
    incarnations.dedup();
    let row = Row {
        native_id: migration::stable_id("feedback", &f.scope.upstream_owner_id, &source_id),
        source_id,
        sha256: "e".repeat(64),
        original: json!({"recall_id":"recall_é","memory_item_id":f.record.id,"owner_id":f.scope.upstream_owner_id,"scope_type":null,"scope_id":null,"feedback_note":"Synthetic note 😀","label_excluded":true,"helpfulness_score":0.75}),
        item_id: f.record.id.clone(),
        revision: f.record.revision,
        lineage_id: f.record.lineage_id,
        lineages: vec![f.record.lineage_id],
        incarnations,
        sensitivity: f.record.sensitivity.clone(),
        learning_eligible: false,
    };
    let mut p = Manifest {
        contract_version: VERSION.into(),
        source_head: items.source_head,
        source_manifest_sha256: items.source_manifest_sha256,
        snapshot_id: items.snapshot_id,
        mapping: items.mapping,
        rows: vec![],
        production_ready: false,
    };
    pin(&mut p, &row);
    (f, p, row)
}
fn pin(p: &mut Manifest, r: &Row) {
    p.rows = vec![Receipt {
        native_id: r.native_id,
        source_id: r.source_id.clone(),
        sha256: hex::encode(Sha256::digest(serde_json::to_vec(r).unwrap())),
    }];
}
async fn import(f: &Fixture, p: &Manifest, r: &Row) {
    f.store
        .begin_metrix_feedback(&f.scope, &f.fence, p)
        .await
        .unwrap();
    f.store
        .import_metrix_feedback_row(&f.scope, &f.fence, p, &serde_json::to_string(r).unwrap())
        .await
        .unwrap();
}
#[tokio::test]
async fn metrix_feedback_exact_replay_preserves_labels_without_learning_and_scopes_export() {
    let (mut f, p, row) = setup().await;
    import(&f, &p, &row).await;
    f.store
        .finish_metrix_feedback(&f.scope, &f.fence, &p)
        .await
        .unwrap();
    import(&f, &p, &row).await;
    let counts:(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM memory_metrix_feedback_history WHERE binding_id=$1),(SELECT count(*) FROM memory_feedback WHERE binding_id=$1),(SELECT count(*) FROM memory_retrieval_receipts WHERE binding_id=$1)")
        .bind(f.scope.binding_id).fetch_one(&f.store.pool).await.unwrap();
    assert_eq!(counts, (1, 0, 0));
    let evidence = crate::memory::evidence::Evidence::new(f.store.clone(), false);
    let snapshot = f
        .store
        .enumerate(&f.scope, &f.fence)
        .await
        .unwrap()
        .snapshot_revision;
    assert_eq!(
        evidence
            .export_metrix_feedback(&f.scope, &f.fence, snapshot, None)
            .await
            .unwrap()["rows"],
        json!([])
    );
    f.scope.sensitivities.push("sensitive".into());
    f.scope.grant_revision=sqlx::query_scalar("UPDATE memory_facade_grants SET sensitivities=$2,revision=revision+1 WHERE binding_id=$1 RETURNING revision")
        .bind(f.scope.binding_id).bind(&f.scope.sensitivities).fetch_one(&f.store.pool).await.unwrap();
    let snapshot = f
        .store
        .enumerate(&f.scope, &f.fence)
        .await
        .unwrap()
        .snapshot_revision;
    let export = evidence
        .export_metrix_feedback(&f.scope, &f.fence, snapshot, None)
        .await
        .unwrap();
    assert_eq!(export["rows"][0]["original"], row.original);
    assert_eq!(export["learning_eligible"], false);
    assert!(evidence
        .export_metrix_feedback(&f.scope, &f.fence, snapshot + 1, None)
        .await
        .is_err());
}
#[tokio::test]
async fn metrix_feedback_forged_dependencies_eligibility_and_payload_drift_are_refused() {
    for fault in ["dependency", "eligibility", "owner"] {
        let (f, mut p, mut row) = setup().await;
        match fault {
            "dependency" => row.lineages.clear(),
            "eligibility" => row.learning_eligible = true,
            _ => row.original["owner_id"] = json!("other"),
        }
        pin(&mut p, &row);
        f.store
            .begin_metrix_feedback(&f.scope, &f.fence, &p)
            .await
            .unwrap();
        assert!(f
            .store
            .import_metrix_feedback_row(
                &f.scope,
                &f.fence,
                &p,
                &serde_json::to_string(&row).unwrap()
            )
            .await
            .is_err());
    }
    let (f, p, row) = setup().await;
    import(&f, &p, &row).await;
    assert!(sqlx::query(
        "UPDATE memory_metrix_feedback_history SET lineages=ARRAY[]::uuid[] WHERE binding_id=$1"
    )
    .bind(f.scope.binding_id)
    .execute(&f.store.pool)
    .await
    .is_err());
    sqlx::query("UPDATE memory_metrix_feedback_history SET payload=jsonb_set(payload,'{original,feedback_note}','\"changed\"') WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.store.pool).await.unwrap();
    assert_eq!(
        f.store
            .finish_metrix_feedback(&f.scope, &f.fence, &p)
            .await
            .unwrap_err(),
        Error::Conflict
    );
}
#[tokio::test]
async fn metrix_feedback_erasure_scrubs_hashes_and_blocks_old_snapshot_replay() {
    let (mut f, p, row) = setup().await;
    import(&f, &p, &row).await;
    let selector = family::Selector::Item {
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
    f.fence.deletion_watermark = 1;
    let remaining:i64=sqlx::query_scalar("SELECT count(*) FROM memory_metrix_feedback_history WHERE binding_id=$1 AND (payload IS NOT NULL OR sha256 IS NOT NULL OR projection_sha256 IS NOT NULL)")
        .bind(f.scope.binding_id).fetch_one(&f.store.pool).await.unwrap();
    assert_eq!(remaining, 0);
    use crate::memory::jobs::family::Family;
    let evidence = crate::memory::evidence::Evidence::new(f.store.clone(), false);
    assert!(evidence
        .verify_absent(&f.scope, &f.fence, job)
        .await
        .unwrap());
    assert!(evidence.erase_batch(&f.scope, &f.fence, job).await.unwrap());
    assert!(f
        .store
        .begin_metrix_feedback(&f.scope, &f.fence, &p)
        .await
        .is_err());
    assert!(sqlx::query("UPDATE memory_metrix_feedback_history SET payload=$2,sha256=repeat('e',64),projection_sha256=repeat('e',64) WHERE binding_id=$1")
        .bind(f.scope.binding_id).bind(json!(row)).execute(&f.store.pool).await.is_err());
}
#[tokio::test]
async fn metrix_feedback_rejects_missing_rows_and_snapshot_change() {
    let (f, p, row) = setup().await;
    f.store
        .begin_metrix_feedback(&f.scope, &f.fence, &p)
        .await
        .unwrap();
    assert_eq!(
        f.store
            .finish_metrix_feedback(&f.scope, &f.fence, &p)
            .await
            .unwrap_err(),
        Error::Incomplete
    );
    let mut other = p.clone();
    other.snapshot_id = Uuid::new_v4();
    assert!(f
        .store
        .import_metrix_feedback_row(
            &f.scope,
            &f.fence,
            &other,
            &serde_json::to_string(&row).unwrap()
        )
        .await
        .is_err());
}
