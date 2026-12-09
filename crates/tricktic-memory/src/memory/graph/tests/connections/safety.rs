use super::*;

#[tokio::test]
async fn mem119_source_lifecycle_and_scope_reconcile_without_trust_elevation() {
    if skip() {
        return;
    }
    let f = fixture().await;
    let sources = prepare(&f).await;
    let check = |value: &Value, id: &str| {
        value["connection_trace"]["extracted_links"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["source_id"] == id)
    };
    let first = graph(&f, "Explain [Upload failure]").await;
    assert!(check(&first, "mem_conn_merged"));
    // Contradictory causes remain separate attributed assertions.
    assert!(check(&first, "mem_conn_problem") && check(&first, "mem_conn_contradiction"));
    assert!(!check(&first, "mem_conn_injection") && !check(&first, "mem_conn_negation"));
    // Source withdrawal through its erasure fence takes effect before graph cleanup.
    f.erase(&sources[2]).await;
    sqlx::query("UPDATE memory_item_sources SET payload=NULL WHERE incarnation_id=$1")
        .bind(sources[2].incarnation)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(!check(
        &graph(&f, "Explain [Upload failure]").await,
        "mem_conn_merged"
    ));
    // Current source content must still match extraction-time content.
    revise(&f, "mem_conn_fix", |r| {
        r.content = "Retry patch was disproved.".into()
    })
    .await;
    assert!(!check(
        &graph(&f, "Explain [Upload failure]").await,
        "mem_conn_fix"
    ));
    // Obsolete decisions disappear; supersession never archives another record itself.
    revise(&f, "mem_conn_decision", |r| {
        r.valid_until = Some("2026-01-01T00:00:00Z".into())
    })
    .await;
    assert!(!check(
        &graph(&f, "Explain [Streaming decision]").await,
        "mem_conn_decision"
    ));
    // Current scope and repository changes are checked before graph names and links.
    revise(&f, "mem_conn_contradiction", |r| {
        r.applicability = Applicability::Quarantine
    })
    .await;
    assert!(!check(
        &graph(&f, "Explain [Upload failure]").await,
        "mem_conn_contradiction"
    ));
    let foreign = fixture().await;
    assert_eq!(
        graph(&foreign, "Explain [Upload failure]").await["connection_trace"]["abstention"],
        "missing_or_ambiguous_seed"
    );
    f.erase(&sources[0]).await;
    assert!(!check(
        &graph(&f, "Explain [Streaming decision]").await,
        "mem_conn_problem"
    ));
    sqlx::query("UPDATE memory_item_store_state SET permission_revision=permission_revision+1 WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    assert!(connections::evaluate(
        &retrieval(&f),
        &f.scope,
        &f.fence,
        query("Explain [Upload failure]")
    )
    .await
    .is_err());
}

#[tokio::test]
async fn mem119_ambiguity_applicability_and_query_filters_fail_closed() {
    if skip() {
        return;
    }
    let f = fixture().await;
    prepare(&f).await;
    // A second kind with the exact same name must not be collapsed by vocabulary.
    let evidence: Uuid = sqlx::query_scalar(
        "SELECT id FROM memory_graph_evidence WHERE source_id='mem_conn_injection'",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    let duplicate = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_graph_entities(id,binding_id,applicability_key,kind,canonical_name,normalized_name) VALUES($1,$2,$2,'task','Upload failure','upload-failure')")
        .bind(duplicate).bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_graph_memberships(entity_id,evidence_id,names) VALUES($1,$2,'[\"Upload failure\"]')")
        .bind(duplicate).bind(evidence).execute(&f.pool).await.unwrap();
    assert_eq!(
        graph(&f, "Explain [Upload failure]").await["connection_trace"]["abstention"],
        "missing_or_ambiguous_seed"
    );
    // Narrower requested sensitivities and record entity filters also constrain discovery.
    let mut q = query("Explain [Streaming decision]");
    q.allowed_sensitivities = vec!["internal".into()];
    assert_eq!(
        connections::evaluate(&retrieval(&f), &f.scope, &f.fence, q)
            .await
            .unwrap()["connection_trace"]["abstention"],
        "missing_or_ambiguous_seed"
    );
    let mut q = query("Explain [Streaming decision]");
    q.entity_id = Some("unrelated".into());
    assert_eq!(
        connections::evaluate(&retrieval(&f), &f.scope, &f.fence, q)
            .await
            .unwrap()["connection_trace"]["abstention"],
        "missing_or_ambiguous_seed"
    );
    // Moving a current record to an unavailable workspace cannot expose its names.
    for id in ["mem_conn_decision", "mem_conn_supersession"] {
        revise(&f, id, |r| r.applicability = Applicability::Quarantine).await;
    }
    assert_eq!(
        graph(&f, "Explain [Streaming decision]").await["connection_trace"]["abstention"],
        "missing_or_ambiguous_seed"
    );
}

#[tokio::test]
async fn mem119_cycles_fanout_and_erasure_are_bounded() {
    if skip() {
        return;
    }
    let f = fixture().await;
    for n in 0..24 {
        let mut record = f.record.clone();
        record.id = format!("mem_conn_fanout_{n:02}");
        record.lineage_id = Uuid::new_v4();
        record.content = format!("Hub fixes Leaf {n}.\nLeaf {n} resolves Hub.");
        record.title = "Synthetic relation".into();
        record.summary.clear();
        let source = f.add(record).await;
        let mut r = f.reference.clone();
        r.sources = vec![source];
        f.seed(&r, &["Hub", &format!("Leaf {n}")]).await;
    }
    let value = graph(&f, "Explain [Hub]").await;
    let trace = &value["connection_trace"];
    assert!(trace["visited_nodes"].as_u64().unwrap() <= 16);
    assert!(trace["traversed_edges"].as_u64().unwrap() <= 32);
    assert!(trace["added"].as_array().unwrap().len() <= 8);
    assert!(trace["citations"]
        .as_array()
        .unwrap()
        .iter()
        .all(|c| c["depth"].as_u64().unwrap() <= 3));
    assert!(trace["citations"].as_array().unwrap().len() >= 2);
    // Physically erase through the existing graph family and verify absence.
    use crate::memory::jobs::family::Family;
    let ledger = f.erase(&f.reference.sources[0]).await;
    assert!(f
        .graph
        .erase_batch(&f.scope, &f.fence, ledger)
        .await
        .unwrap());
    assert!(f
        .graph
        .verify_absent(&f.scope, &f.fence, ledger)
        .await
        .unwrap());
}

async fn revise(f: &Fixture, id: &str, change: impl FnOnce(&mut Record)) {
    use crate::memory::store::items::{Confirmation, Edit};
    let mut record = f
        .graph
        .store
        .detail(&f.scope, &f.fence, id)
        .await
        .unwrap()
        .record;
    change(&mut record);
    let mut edit = Edit {
        expected_revision: record.revision,
        replacement: record,
        applicability_confirmation: None,
    };
    if matches!(edit.replacement.applicability, Applicability::Quarantine) {
        let preview = f
            .graph
            .store
            .preview_applicability(&f.scope, &f.fence, id, &edit)
            .await
            .unwrap();
        edit.applicability_confirmation = Some(Confirmation {
            preview_id: preview.id,
            digest: preview.digest,
        });
    }
    f.graph
        .store
        .edit(
            &f.scope,
            &f.fence,
            id,
            Uuid::new_v4(),
            &Uuid::new_v4().to_string(),
            edit,
        )
        .await
        .unwrap();
}
