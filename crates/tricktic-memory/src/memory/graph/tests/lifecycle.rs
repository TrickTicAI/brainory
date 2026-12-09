use super::*;
use crate::memory::jobs::family::Family;
#[tokio::test]
async fn current_applicability_is_rechecked_before_graph_disclosure() {
    if skip() {
        return;
    }
    use crate::memory::store::items::{Confirmation, Edit};
    let f = fixture().await;
    f.seed(&f.reference, &["Private database", "Private service"])
        .await;
    let entity = f.id("Private database").await;
    assert_eq!(
        f.page(Query::default(), "entities").await["entities"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    // Apply a real reviewed owner demotion after graph extraction. Historical
    // graph evidence remains, but may not disclose the quarantined lineage.
    let mut replacement = f.record.clone();
    replacement.applicability = Applicability::Quarantine;
    let mut edit = Edit {
        expected_revision: 1,
        replacement,
        applicability_confirmation: None,
    };
    let preview = f
        .graph
        .store
        .preview_applicability(&f.scope, &f.fence, &f.record.id, &edit)
        .await
        .unwrap();
    edit.applicability_confirmation = Some(Confirmation {
        preview_id: preview.id,
        digest: preview.digest,
    });
    let receipt = f
        .graph
        .store
        .edit(
            &f.scope,
            &f.fence,
            &f.record.id,
            Uuid::new_v4(),
            "demote",
            edit,
        )
        .await
        .unwrap();
    assert!(f.page(Query::default(), "entities").await["entities"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        f.graph
            .page(
                &f.scope,
                &f.fence,
                Query {
                    focus_entity_id: Some(entity),
                    ..Default::default()
                },
                "neighborhood"
            )
            .await,
        Err(Error::NotFound)
    );
    let retained: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_graph_evidence WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(retained, 1);
    // A subsequent exact owner-reviewed promotion restores visibility without
    // rewriting or deleting the original evidence/provenance.
    let mut replacement = f
        .graph
        .store
        .detail(&f.scope, &f.fence, &receipt.item_id)
        .await
        .unwrap()
        .record;
    replacement.applicability = f.record.applicability.clone();
    let mut edit = Edit {
        expected_revision: 2,
        replacement,
        applicability_confirmation: None,
    };
    let preview = f
        .graph
        .store
        .preview_applicability(&f.scope, &f.fence, &receipt.item_id, &edit)
        .await
        .unwrap();
    edit.applicability_confirmation = Some(Confirmation {
        preview_id: preview.id,
        digest: preview.digest,
    });
    f.graph
        .store
        .edit(
            &f.scope,
            &f.fence,
            &receipt.item_id,
            Uuid::new_v4(),
            "promote",
            edit,
        )
        .await
        .unwrap();
    assert_eq!(
        f.page(Query::default(), "entities").await["entities"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}
#[tokio::test]
async fn candidate_evidence_and_inherited_source_erasure_preserve_unrelated_links() {
    if skip() {
        return;
    }
    let f = fixture().await;
    let v = f
        .graph
        .store
        .detail(&f.scope, &f.fence, &f.record.id)
        .await
        .unwrap();
    let mut record = f.record.clone();
    record.id = format!("mem_{}", Uuid::new_v4());
    record.lineage_id = Uuid::new_v4();
    record.lineage_parents = vec![f.record.lineage_id];
    let candidate = f
        .graph
        .store
        .create_candidate(
            &f.scope,
            &f.fence,
            "candidate",
            crate::memory::candidates::Proposal {
                record,
                sources: v.sources,
                target: None,
                admission_id: None,
                forget: false,
            },
        )
        .await
        .unwrap();
    let id = candidate["candidate_id"]
        .as_str()
        .or_else(|| candidate["candidate"]["id"].as_str())
        .unwrap();
    let c = f
        .graph
        .store
        .candidate_detail(&f.scope, &f.fence, id)
        .await
        .unwrap();
    let mut r = f.reference.clone();
    r.sources = vec![SourceRef {
        family: "candidates".into(),
        id: c.id.clone(),
        revision: c.revision,
        lineage: c.proposal.record.lineage_id,
        incarnation: c.proposal.sources[0].incarnation_id,
    }];
    f.seed(&r, &["Proposed service", "Proposed database"]).await;
    let p = f
        .page(
            Query {
                focus_entity_id: Some(f.id("Proposed service").await),
                ..Default::default()
            },
            "neighborhood",
        )
        .await;
    assert_eq!(p["edges"][0]["evidence_memory_candidate_id"], c.id);
    assert!(p["edges"][0]["evidence_memory_item_id"].is_null());
    f.erase(&f.reference.sources[0]).await;
    assert!(f.page(Query::default(), "entities").await["entities"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(!f
        .graph
        .export_page(&f.scope, &f.fence, None)
        .await
        .unwrap()
        .to_string()
        .contains("Proposed"));
}
#[tokio::test]
async fn idempotent_extraction_rename_merge_collision_and_preview_drift() {
    if skip() {
        return;
    }
    let f = fixture().await;
    f.seed(&f.reference, &["Database", "Service", "Host"]).await;
    f.seed(&f.reference, &["Database", "Service", "Host"]).await;
    let p = f.page(Query::default(), "entities").await;
    assert_eq!(p["entities"].as_array().unwrap().len(), 3);
    let id = f.id("Database").await;
    let target = f.id("Service").await;
    assert_eq!(
        f.graph
            .rename(
                &f.scope,
                &f.fence,
                id,
                Query::default(),
                "collision",
                1,
                "Service"
            )
            .await,
        Err(Error::Conflict)
    );
    let preview = f
        .graph
        .merge_preview(&f.scope, &f.fence, id, target, Query::default())
        .await
        .unwrap();
    f.graph
        .rename(
            &f.scope,
            &f.fence,
            target,
            Query::default(),
            "rename",
            1,
            "Isolated Service",
        )
        .await
        .unwrap();
    assert_eq!(
        f.graph
            .merge(
                &f.scope,
                &f.fence,
                id,
                target,
                Query::default(),
                "stale",
                1,
                preview["id"].as_str().unwrap().parse().unwrap(),
                preview["digest"].as_str().unwrap()
            )
            .await,
        Err(Error::Conflict)
    );
    let preview = f
        .graph
        .merge_preview(&f.scope, &f.fence, id, target, Query::default())
        .await
        .unwrap();
    let result = f
        .graph
        .merge(
            &f.scope,
            &f.fence,
            id,
            target,
            Query::default(),
            "merge",
            1,
            preview["id"].as_str().unwrap().parse().unwrap(),
            preview["digest"].as_str().unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(result["id"], json!(target));
    assert_eq!(
        f.page(Query::default(), "entities").await["entities"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let n = f
        .page(
            Query {
                focus_entity_id: Some(target),
                ..Default::default()
            },
            "neighborhood",
        )
        .await;
    assert_eq!(n["edges"].as_array().unwrap().len(), 1);
    assert!(n["edges"][0]["provenance"]["merged_provenance"].is_object());
    let archive = f.graph.export_page(&f.scope, &f.fence, None).await.unwrap();
    let evidence = archive["items"][0]["evidence"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let snapshot = archive["snapshot_revision"].as_i64().unwrap();
    let history = f
        .graph
        .export_history(&f.scope, &f.fence, evidence, snapshot, None)
        .await
        .unwrap();
    assert_eq!(
        history["items"].as_array().unwrap().len(),
        2,
        "both original source relationships survive merge in history"
    );
    assert!(history["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|h| h["payload"]["provenance"]["source"]["id"] == f.record.id));
    let repeat = f
        .graph
        .merge(
            &f.scope,
            &f.fence,
            id,
            target,
            Query::default(),
            "merge",
            1,
            preview["id"].as_str().unwrap().parse().unwrap(),
            preview["digest"].as_str().unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(repeat, result);
    f.seed(&f.reference, &["Database"]).await;
    assert_eq!(
        f.page(Query::default(), "entities").await["entities"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "old alias resolves to survivor"
    );
}
#[tokio::test]
async fn shared_evidence_erasure_and_no_resurrection() {
    if skip() {
        return;
    }
    let f = fixture().await;
    f.seed(&f.reference, &["Database", "Service"]).await;
    let mut record = f.record.clone();
    record.id = format!("mem_{}", Uuid::new_v4());
    record.lineage_id = Uuid::new_v4();
    let src = f.add(record).await;
    let mut r = f.reference.clone();
    r.sources = vec![src];
    f.seed(&r, &["Database", "Host"]).await;
    let ledger = f.erase(&f.reference.sources[0]).await;
    assert!(f
        .graph
        .verify_absent(&f.scope, &f.fence, ledger)
        .await
        .unwrap());
    let p = f.page(Query::default(), "entities").await;
    assert_eq!(p["entities"].as_array().unwrap().len(), 2);
    assert!(!serde_json::to_string(&p).unwrap().contains("Service"));
    let mut a = f
        .graph
        .store
        .access(&f.scope, &f.fence, "remember", true)
        .await
        .unwrap();
    assert!(load(&mut a.tx, &f.reference).await.is_err());
    drop(a);
    let exported = f.graph.export_page(&f.scope, &f.fence, None).await.unwrap();
    assert_eq!(exported["items"].as_array().unwrap().len(), 1);
    assert!(!exported.to_string().contains("Service"));
}
#[tokio::test]
async fn superseded_evidence_follows_lifecycle_without_rewriting_provenance() {
    if skip() {
        return;
    }
    let f = fixture().await;
    f.seed(&f.reference, &["Database", "Service"]).await;
    let id = f.id("Database").await;
    let mut record = f.record.clone();
    record.id = format!("mem_{}", Uuid::new_v4());
    record.revision = 2;
    record.predecessor_id = Some(f.record.id.clone());
    record.recorded_from = "2026-02-01T00:00:00Z".into();
    // Normal edit supplies the immutable successor and owner-review evidence.
    f.graph
        .store
        .edit(
            &f.scope,
            &f.fence,
            &f.record.id,
            Uuid::new_v4(),
            "archive",
            crate::memory::store::items::Edit {
                expected_revision: 1,
                replacement: {
                    record.status = "archived".into();
                    record
                },
                applicability_confirmation: None,
            },
        )
        .await
        .unwrap();
    assert!(f.page(Query::default(), "entities").await["entities"]
        .as_array()
        .unwrap()
        .is_empty());
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_graph_memberships WHERE entity_id=$1")
            .bind(id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(count, 1);
    assert_eq!(
        f.graph.export_page(&f.scope, &f.fence, None).await.unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}
