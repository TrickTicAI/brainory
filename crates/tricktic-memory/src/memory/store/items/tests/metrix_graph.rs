use super::*;
use crate::memory::store::items::metrix::{
    self as migration,
    graph::{Evidence, Manifest, Receipt, Row, VERSION},
};
use sha2::{Digest, Sha256};

async fn setup() -> (Fixture, Manifest, Row) {
    setup_source(false).await
}
async fn setup_source(usable: bool) -> (Fixture, Manifest, Row) {
    let (f, mut items, mut raw) = super::metrix::setup().await;
    if usable {
        let mut value: Value = serde_json::from_str(&raw).unwrap();
        value["items"][0]["sources"][0]["metadata"] = serde_json::json!({});
        raw = serde_json::to_string(&value).unwrap();
        items.groups[0].sha256 = hex::encode(Sha256::digest(raw.as_bytes()));
    }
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
    let candidates = migration::candidates::Manifest {
        contract_version: migration::candidates::VERSION.into(),
        source_head: items.source_head.clone(),
        source_manifest_sha256: items.source_manifest_sha256.clone(),
        snapshot_id: items.snapshot_id,
        mapping: items.mapping.clone(),
        groups: vec![],
        production_ready: false,
    };
    f.store
        .begin_metrix_candidates(&f.scope, &f.fence, &candidates)
        .await
        .unwrap();
    f.store
        .finish_metrix_candidates(&f.scope, &f.fence, &candidates)
        .await
        .unwrap();
    let v: f64 = 1.0;
    let version = f
        .store
        .detail(&f.scope, &f.fence, &f.record.id)
        .await
        .unwrap();
    let evidence = Evidence {
        family: "items".into(),
        source_id: f.record.id.clone(),
        revision: f.record.revision,
        lineage_id: f.record.lineage_id,
        lineages: vec![f.record.lineage_id],
        incarnations: version.sources.iter().map(|s| s.incarnation_id).collect(),
        sensitivity: f.record.sensitivity.clone(),
        applicability: f.record.applicability.clone(),
        potentially_serving: true,
    };
    let source = format!("memgraphfail_{}", f.scope.binding_id);
    let row = Row {
        relation: "memory_graph_retrieval_failures".into(),
        source_id: source.clone(),
        native_id: migration::stable_id("graph_failure", &f.scope.upstream_owner_id, &source),
        sha256: "e".repeat(64),
        original: serde_json::json!({"id":source,"owner_id":f.scope.upstream_owner_id,"scope_type":f.scope.scope_type,
            "scope_id":f.scope.upstream_project_id,"source_memory_item_id":f.record.id,"query_text":"Synthetic graph question","weight":v}),
        links: serde_json::json!({}),
        evidence: vec![evidence.clone()],
        dependencies: vec![evidence],
        names: None,
    };
    let mut plan = Manifest {
        contract_version: VERSION.into(),
        source_head: items.source_head,
        source_manifest_sha256: items.source_manifest_sha256,
        snapshot_id: items.snapshot_id,
        mapping: items.mapping,
        rows: vec![],
        native_import_complete: false,
        production_ready: false,
    };
    pin(&mut plan, &row);
    (f, plan, row)
}
fn pin(plan: &mut Manifest, row: &Row) {
    plan.rows = vec![Receipt {
        relation: row.relation.clone(),
        source_id: row.source_id.clone(),
        native_id: row.native_id,
        sha256: hex::encode(Sha256::digest(serde_json::to_vec(row).unwrap())),
    }];
}
async fn import(f: &Fixture, p: &Manifest, row: &Row) {
    f.store
        .begin_metrix_graph(&f.scope, &f.fence, p)
        .await
        .unwrap();
    f.store
        .import_metrix_graph_row(&f.scope, &f.fence, p, &serde_json::to_string(row).unwrap())
        .await
        .unwrap();
}
#[tokio::test]
async fn graph_history_replays_exact_rows_without_creating_serving_evidence() {
    let (f, p, row) = setup().await;
    import(&f, &p, &row).await;
    f.store
        .finish_metrix_graph(&f.scope, &f.fence, &p)
        .await
        .unwrap();
    import(&f, &p, &row).await;
    f.store
        .finish_metrix_graph(&f.scope, &f.fence, &p)
        .await
        .unwrap();
    let counts:(i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM memory_metrix_graph_history WHERE binding_id=$1),(SELECT count(*) FROM memory_graph_evidence WHERE binding_id=$1)")
        .bind(f.scope.binding_id).fetch_one(&f.store.pool).await.unwrap();
    assert_eq!(counts, (1, 0));
    assert!(sqlx::query(
        "UPDATE memory_metrix_graph_history SET lineages=ARRAY[]::uuid[] WHERE binding_id=$1"
    )
    .bind(f.scope.binding_id)
    .execute(&f.store.pool)
    .await
    .is_err());
    let graph = crate::memory::graph::Graph::from_store(f.store.clone());
    let snapshot = f
        .store
        .enumerate(&f.scope, &f.fence)
        .await
        .unwrap()
        .snapshot_revision;
    let exported = graph
        .export_migration_history(&f.scope, &f.fence, snapshot, None)
        .await
        .unwrap();
    assert_eq!(exported["items"][0]["original"], row.original);
    assert_eq!(exported["serving_evidence"], false);
    assert!(graph
        .export_migration_history(&f.scope, &f.fence, snapshot + 1, None)
        .await
        .is_err());
}
#[tokio::test]
async fn graph_completion_rejects_missing_dependencies_and_payload_drift() {
    let (f, mut p, mut row) = setup().await;
    row.evidence.clear();
    pin(&mut p, &row);
    import(&f, &p, &row).await;
    assert_eq!(
        f.store
            .finish_metrix_graph(&f.scope, &f.fence, &p)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    let (f, p, row) = setup().await;
    import(&f, &p, &row).await;
    sqlx::query("UPDATE memory_metrix_graph_history SET payload=jsonb_set(payload,'{original,query_text}','\"changed\"') WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.store.pool).await.unwrap();
    assert_eq!(
        f.store
            .finish_metrix_graph(&f.scope, &f.fence, &p)
            .await
            .unwrap_err(),
        Error::Conflict
    );
}
#[tokio::test]
async fn graph_source_erasure_scrubs_history_hashes_and_invalidates_retry() {
    let (mut f, p, row) = setup().await;
    import(&f, &p, &row).await;
    f.store
        .finish_metrix_graph(&f.scope, &f.fence, &p)
        .await
        .unwrap();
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
    let remaining:i64=sqlx::query_scalar("SELECT count(*) FROM memory_metrix_graph_history WHERE binding_id=$1 AND (payload IS NOT NULL OR sha256 IS NOT NULL OR projection_sha256 IS NOT NULL)")
        .bind(f.scope.binding_id).fetch_one(&f.store.pool).await.unwrap();
    assert_eq!(remaining, 0);
    let graph = crate::memory::graph::Graph::from_store(f.store.clone());
    let snapshot = f
        .store
        .enumerate(&f.scope, &f.fence)
        .await
        .unwrap()
        .snapshot_revision;
    assert_eq!(
        graph
            .export_migration_history(&f.scope, &f.fence, snapshot, None)
            .await
            .unwrap()["items"],
        serde_json::json!([])
    );
    use crate::memory::jobs::family::Family;
    assert!(graph.verify_absent(&f.scope, &f.fence, job).await.unwrap());
    assert!(sqlx::query("UPDATE memory_metrix_graph_history SET payload=$2,sha256=repeat('e',64),projection_sha256=repeat('e',64) WHERE binding_id=$1")
        .bind(f.scope.binding_id).bind(serde_json::to_value(&row).unwrap()).execute(&f.store.pool).await.is_err());
    assert!(f
        .store
        .import_metrix_graph_row(
            &f.scope,
            &f.fence,
            &p,
            &serde_json::to_string(&row).unwrap()
        )
        .await
        .is_err());
}
#[tokio::test]
async fn graph_history_requires_same_source_snapshot_and_owner_scope() {
    let (f, mut p, _) = setup().await;
    p.snapshot_id = Uuid::new_v4();
    assert_eq!(
        f.store
            .begin_metrix_graph(&f.scope, &f.fence, &p)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    p.mapping.source_owner = "other-owner".into();
    assert_eq!(
        f.store
            .begin_metrix_graph(&f.scope, &f.fence, &p)
            .await
            .unwrap_err(),
        Error::Invalid
    );
}

async fn serving_setup(usable: bool) -> (Fixture, Manifest, Vec<Row>) {
    serving_setup_window(usable, None).await
}
async fn serving_setup_window(usable: bool, until: Option<&str>) -> (Fixture, Manifest, Vec<Row>) {
    let (f, mut p, failure) = setup_source(usable).await;
    let mut rows = vec![failure.clone()];
    for label in ["entity-left", "entity-right"] {
        let source = format!("{label}-{}", f.scope.binding_id);
        rows.push(Row {
            relation: "memory_entities".into(),
            source_id: source.clone(),
            native_id: migration::stable_id("graph_entity", &f.scope.upstream_owner_id, &source),
            sha256: "a".repeat(64),
            original: serde_json::json!({"id":source,"owner_id":f.scope.upstream_owner_id,
                "scope_type":f.scope.scope_type,"scope_id":f.scope.upstream_project_id,
                "canonical_name":source,"kind":"concept","status":"active"}),
            links: serde_json::json!({}),
            evidence: failure.evidence.clone(),
            dependencies: failure.dependencies.clone(),
            names: Some(vec![source]),
        });
    }
    let edge_source = format!("edge-serving-{}", f.scope.binding_id);
    rows.push(Row {
        relation:"memory_graph_edges".into(),source_id:edge_source.clone(),
        native_id:migration::stable_id("graph_edge",&f.scope.upstream_owner_id,&edge_source),
        sha256:"b".repeat(64),
        original:serde_json::json!({"id":edge_source,"owner_id":f.scope.upstream_owner_id,
            "scope_type":f.scope.scope_type,"scope_id":f.scope.upstream_project_id,
            "source_entity_id":rows[1].source_id,"target_entity_id":rows[2].source_id,
            "evidence_memory_item_id":f.record.id,"justification_failure_id":failure.source_id,
            "relation_kind":"depends_on","confidence":"likely","valid_from":"2026-01-01T00:00:00Z",
            "recorded_at":"2026-01-02T00:00:00Z","valid_until":until}),
        links:serde_json::json!({"source_entity_id":rows[1].native_id,"target_entity_id":rows[2].native_id,
            "justification_failure_id":failure.native_id,"superseded_by_edge_id":null}),
        evidence:failure.evidence.clone(),dependencies:failure.dependencies.clone(),names:None,
    });
    p.rows = rows
        .iter()
        .map(|row| Receipt {
            relation: row.relation.clone(),
            source_id: row.source_id.clone(),
            native_id: row.native_id,
            sha256: hex::encode(Sha256::digest(serde_json::to_vec(row).unwrap())),
        })
        .collect();
    for row in &rows {
        import(&f, &p, row).await;
    }
    f.store
        .finish_metrix_graph(&f.scope, &f.fence, &p)
        .await
        .unwrap();
    (f, p, rows)
}
async fn materialize(f: &Fixture, p: &Manifest, rows: &[Row]) {
    for row in rows {
        f.store
            .materialize_metrix_graph_row(&f.scope, &f.fence, p, row.native_id)
            .await
            .unwrap_or_else(|e| panic!("materialize synthetic {}: {e}", row.source_id));
    }
}
#[tokio::test]
async fn imported_graph_serves_original_ids_and_edges_with_exact_replay() {
    let (f, p, rows) = serving_setup(true).await;
    materialize(&f, &p, &rows).await;
    let snapshot: i64 = sqlx::query_scalar(
        "SELECT snapshot_revision FROM memory_item_store_state WHERE binding_id=$1",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&f.store.pool)
    .await
    .unwrap();
    materialize(&f, &p, &rows).await;
    let after: i64 = sqlx::query_scalar(
        "SELECT snapshot_revision FROM memory_item_store_state WHERE binding_id=$1",
    )
    .bind(f.scope.binding_id)
    .fetch_one(&f.store.pool)
    .await
    .unwrap();
    assert_eq!(snapshot, after);
    let (entities,edges,visible):(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM memory_graph_entities WHERE binding_id=$1),(SELECT count(*) FROM memory_graph_relations r JOIN memory_graph_evidence e ON e.id=r.evidence_id WHERE e.binding_id=$1),(SELECT count(*) FROM memory_graph_visible_evidence($1,$2,NULL,NULL))")
        .bind(f.scope.binding_id).bind(&f.scope.sensitivities).fetch_one(&f.store.pool).await.unwrap();
    assert_eq!((entities, edges, visible), (2, 1, 3));
    let edge: (Uuid, String, String) = sqlx::query_as(
        "SELECT id,relation_kind,confidence FROM memory_graph_relations WHERE id=$1",
    )
    .bind(rows[3].native_id)
    .fetch_one(&f.store.pool)
    .await
    .unwrap();
    assert_eq!(
        edge,
        (rows[3].native_id, "depends_on".into(), "likely".into())
    );
    // Current owner-reviewed quarantine affects reads without reimporting.
    let mut replacement = f.record.clone();
    replacement.applicability = Applicability::Quarantine;
    let mut change = Edit {
        expected_revision: f.record.revision,
        replacement,
        applicability_confirmation: None,
    };
    let preview = f
        .store
        .preview_applicability(&f.scope, &f.fence, &f.record.id, &change)
        .await
        .unwrap();
    change.applicability_confirmation = Some(Confirmation {
        preview_id: preview.id,
        digest: preview.digest,
    });
    f.store
        .edit(
            &f.scope,
            &f.fence,
            &f.record.id,
            Uuid::new_v4(),
            "quarantine-imported-graph",
            change,
        )
        .await
        .unwrap();
    let visible: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_graph_visible_evidence($1,$2,NULL,NULL)")
            .bind(f.scope.binding_id)
            .bind(&f.scope.sensitivities)
            .fetch_one(&f.store.pool)
            .await
            .unwrap();
    assert_eq!(visible, 0);
}
#[tokio::test]
async fn imported_graph_cannot_trust_converter_hint_over_revoked_sources() {
    let (f, p, rows) = serving_setup(false).await;
    assert!(rows[3].evidence[0].potentially_serving);
    materialize(&f, &p, &rows).await;
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_graph_evidence WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.store.pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
}
#[tokio::test]
async fn imported_graph_erasure_removes_serving_names_edges_and_replay() {
    let (mut f, p, rows) = serving_setup(true).await;
    materialize(&f, &p, &rows).await;
    let selector = family::Selector::Item {
        id: f.record.id.clone(),
    };
    let preview = f
        .store
        .preview_erasure(&f.scope, &f.fence, selector.clone())
        .await
        .unwrap();
    f.store
        .fence(
            &f.scope,
            &f.fence,
            selector,
            Confirmation {
                preview_id: preview.id,
                digest: preview.digest,
            },
            Uuid::new_v4(),
            1,
        )
        .await
        .unwrap();
    f.fence.deletion_watermark = 1;
    let remaining:i64=sqlx::query_scalar("SELECT (SELECT count(*) FROM memory_graph_evidence WHERE binding_id=$1)+(SELECT count(*) FROM memory_graph_entities WHERE binding_id=$1 AND canonical_name<>'')")
        .bind(f.scope.binding_id).fetch_one(&f.store.pool).await.unwrap();
    assert_eq!(remaining, 0);
    assert!(f
        .store
        .materialize_metrix_graph_row(&f.scope, &f.fence, &p, rows[3].native_id)
        .await
        .is_err());
}

#[tokio::test]
async fn imported_graph_keeps_expired_edges_historical() {
    let (f, p, rows) = serving_setup_window(true, Some("2026-01-03T00:00:00Z")).await;
    materialize(&f, &p, &rows).await;
    let counts:(i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM memory_metrix_graph_history WHERE binding_id=$1 AND relation='memory_graph_edges' AND payload IS NOT NULL),(SELECT count(*) FROM memory_graph_relations r JOIN memory_graph_evidence e ON e.id=r.evidence_id WHERE e.binding_id=$1)")
        .bind(f.scope.binding_id).fetch_one(&f.store.pool).await.unwrap();
    assert_eq!(counts, (1, 0));
}

#[tokio::test]
async fn imported_graph_lists_a_source_once_across_entity_and_edge_evidence() {
    let (mut f, p, rows) = serving_setup(true).await;
    materialize(&f, &p, &rows).await;
    sqlx::query("UPDATE memory_item_store_state SET mode='read_only',paused=false,policy_epochs=ARRAY[3,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.store.pool).await.unwrap();
    f.fence.mode = Mode::ReadOnly;
    f.fence.paused = false;
    f.fence.policy_epochs = vec![3, 1, 1];
    let graph = crate::memory::graph::Graph::from_store(f.store.clone());
    let page = graph
        .page(&f.scope, &f.fence, Default::default(), "entities")
        .await
        .unwrap();
    let entities = page["entities"].as_array().unwrap();
    assert_eq!(entities.len(), 2);
    assert!(entities.iter().all(|e| e["item_count"] == 1));
    let items = graph
        .items(&f.scope, &f.fence, rows[1].native_id, Default::default())
        .await
        .unwrap();
    assert_eq!(items["items"].as_array().unwrap().len(), 1);
    assert!(items["next_cursor"].is_null());
}
