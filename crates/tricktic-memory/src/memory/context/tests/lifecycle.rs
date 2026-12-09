use super::*;
use crate::memory::jobs::family::Family;
#[tokio::test]
async fn owned_adapter_history_exports_and_erases_with_its_dependent_pack() {
    let mut f = fixture().await;
    let source = SourceRef {
        family: "context_adapters".into(),
        id: Uuid::new_v4().to_string(),
        revision: 1,
        lineage: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
    };
    let snapshot = AdapterSnapshot {
        subject_kind: "task".into(),
        subject_id: "task_history".into(),
        query: "Fixture context".into(),
        paths: vec![],
        external_references: vec![],
        history: vec![TaskContextReferenceCandidate {
            id: "history_original".into(),
            index_kind: ReferenceIndexKind::History,
            source_kind: ReferenceCandidateKind::Run,
            source_ref: "run_original".into(),
            source_revision: "1".into(),
            derived_from_commit: "a".repeat(40),
            path: "crates/fixture".into(),
            line_start: 1,
            line_end: 1,
            title: "Fixture context".into(),
            summary: "Owned original run history".into(),
            metadata: json!({"finished_at":"2026-01-01T00:00:00Z"}),
            relevance_score: 1.0,
        }],
    };
    f.context
        .register_adapter(
            &f.scope,
            &f.fence,
            source.clone(),
            "normal",
            snapshot.clone(),
        )
        .await
        .unwrap();
    let mut q = f.request();
    q.subject = TaskContextSubject::Task {
        task_id: "task_history".into(),
        path_hints: vec![],
    };
    let pack = f
        .context
        .compose(&f.scope, &f.fence, "history", q.clone())
        .await
        .unwrap();
    assert_eq!(pack.sections.history.entries[0].history_id, "run_original");
    let exported = f
        .context
        .export_events(&f.scope, &f.fence, None)
        .await
        .unwrap();
    assert_eq!(
        exported["adapters"][0]["payload"]["history"][0]["source_ref"],
        "run_original"
    );
    let job = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id,source_incarnation) VALUES($1,$2,$3,1,$4,$5)").bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(job).bind(source.lineage).bind(source.incarnation).execute(&f.pool).await.unwrap();
    sqlx::query("UPDATE memory_item_store_state SET deletion_watermark=1 WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    f.fence.deletion_watermark = 1;
    assert_eq!(
        f.context
            .inspect(&f.scope, &f.fence, &pack.pack_id)
            .await
            .unwrap()["evidence_state"],
        "unavailable"
    );
    assert!(f
        .context
        .export_events(&f.scope, &f.fence, None)
        .await
        .unwrap()["adapters"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        f.context
            .register_adapter(&f.scope, &f.fence, source, "normal", snapshot)
            .await
            .unwrap_err(),
        Error::Denied
    );
    assert_eq!(
        f.context
            .compose(&f.scope, &f.fence, "history-after-erasure", q)
            .await
            .unwrap_err(),
        Error::Unavailable
    );
    assert!(f
        .context
        .erase_batch(&f.scope, &f.fence, job)
        .await
        .unwrap());
}
#[tokio::test]
async fn erasure_fences_retained_prompt_history_receipts_and_restored_copies() {
    let mut f = fixture().await;
    let pack = f
        .context
        .compose(&f.scope, &f.fence, "lifecycle", f.request())
        .await
        .unwrap();
    let backup: Value =
        sqlx::query_scalar("SELECT payload FROM memory_context_packs WHERE pack_id=$1")
            .bind(&pack.pack_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let id: Uuid = sqlx::query_scalar("SELECT id FROM memory_context_packs WHERE pack_id=$1")
        .bind(&pack.pack_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    let export = f
        .context
        .export_page(&f.scope, &f.fence, None)
        .await
        .unwrap();
    assert_eq!(export["packs"].as_array().unwrap().len(), 1);
    let job = Uuid::new_v4();
    assert!(f
        .context
        .erase_batch(&f.scope, &f.fence, job)
        .await
        .is_err());
    sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id,source_incarnation) VALUES($1,$2,$3,1,$4,$4)").bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(job).bind(id).execute(&f.pool).await.unwrap();
    sqlx::query("UPDATE memory_item_store_state SET deletion_watermark=1 WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    f.fence.deletion_watermark = 1;
    assert_eq!(
        f.context
            .inspect(&f.scope, &f.fence, &pack.pack_id)
            .await
            .unwrap()["pack"],
        Value::Null
    );
    assert!(f
        .context
        .erase_batch(&f.scope, &f.fence, job)
        .await
        .unwrap());
    // Restored owned bytes remain fenced and the leaf cleans them before a global barrier opens.
    sqlx::query("UPDATE memory_context_packs SET payload=$2 WHERE id=$1")
        .bind(id)
        .bind(backup)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(!f
        .context
        .verify_absent(&f.scope, &f.fence, job)
        .await
        .unwrap());
    f.context
        .apply_restore_ledger(&f.scope, &f.fence, 1)
        .await
        .unwrap();
    assert!(f
        .context
        .verify_absent(&f.scope, &f.fence, job)
        .await
        .unwrap());
    assert_eq!(
        f.context
            .inspect(&f.scope, &f.fence, &pack.pack_id)
            .await
            .unwrap()["evidence_state"],
        "unavailable"
    );
}

#[tokio::test]
async fn erased_source_cannot_reconstruct_an_owned_pack_from_backup() {
    let mut f = fixture().await;
    let observation = f.observation();
    let source = f.source(observation.clone()).await;
    let mut q = f.request();
    q.source_id = Some(source);
    q.observation_id = Some(observation.id);
    let pack = f
        .context
        .compose(&f.scope, &f.fence, "source-copy", q)
        .await
        .unwrap();
    let backup: Value =
        sqlx::query_scalar("SELECT to_jsonb(p) FROM memory_context_packs p WHERE pack_id=$1")
            .bind(&pack.pack_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let (lineage, incarnation): (Uuid, Uuid) =
        sqlx::query_as("SELECT lineage,incarnation FROM memory_capture_sources WHERE id=$1")
            .bind(source)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let job = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id,source_incarnation) VALUES($1,$2,$3,1,$4,$5)").bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(job).bind(lineage).bind(incarnation).execute(&f.pool).await.unwrap();
    sqlx::query("UPDATE memory_item_store_state SET deletion_watermark=1 WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    f.fence.deletion_watermark = 1;
    sqlx::query("UPDATE memory_context_packs SET payload=$2,sources=$3,scope=$4,fence=$5,request_mac=$6 WHERE pack_id=$1")
        .bind(&pack.pack_id).bind(&backup["payload"]).bind(&backup["sources"]).bind(&backup["scope"]).bind(&backup["fence"]).bind(backup["request_mac"].as_str()).execute(&f.pool).await.unwrap();
    assert_eq!(
        f.context
            .inspect(&f.scope, &f.fence, &pack.pack_id)
            .await
            .unwrap()["evidence_state"],
        "unavailable"
    );
    f.context
        .apply_restore_ledger(&f.scope, &f.fence, 1)
        .await
        .unwrap();
    assert!(f
        .context
        .verify_absent(&f.scope, &f.fence, job)
        .await
        .unwrap());
}

#[tokio::test]
async fn restored_revoked_source_invalidates_pack_replay_inspection_and_export() {
    let f = fixture().await;
    let mut record = f.record.clone();
    record.title = "Fixture context".into();
    record.summary = "Fixture context needs an isolated database; never a live one.".into();
    let id = record.id.clone();
    f.import(vec![record]).await;
    let q = f.request();
    let pack = f
        .context
        .compose(&f.scope, &f.fence, "revocable", q.clone())
        .await
        .unwrap();
    assert_eq!(pack.sections.experiential_gotchas.entries.len(), 1);
    for marker in [
        json!({"revoked":true}),
        json!({"metadata":{"revoked":true}}),
        json!({"metadata":{"deleted_at":"2026-10-23T00:00:00Z"}}),
    ] {
        // Immutable source rows are never rewritten. Simulate a restored pack
        // pointing to an already-revoked imported incarnation in this scratch DB.
        let incarnation = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_item_sources(tenant_id,item_id,id,incarnation_id,payload) SELECT tenant_id,item_id,$2,$3,payload||$4 FROM memory_item_sources WHERE item_id=$1 AND id=$5")
            .bind(&id).bind(incarnation.to_string()).bind(incarnation).bind(&marker).bind(format!("source-{id}"))
            .execute(&f.pool).await.unwrap();
        let mut sources: Vec<SourceRef> = sqlx::query_scalar::<_, Value>(
            "SELECT sources FROM memory_context_packs WHERE pack_id=$1",
        )
        .bind(&pack.pack_id)
        .fetch_one(&f.pool)
        .await
        .map(|v| serde_json::from_value(v).unwrap())
        .unwrap();
        for source in &mut sources {
            if source.family == "items" {
                source.incarnation = incarnation;
            }
        }
        sqlx::query("UPDATE memory_context_packs SET sources=$2 WHERE pack_id=$1")
            .bind(&pack.pack_id)
            .bind(json!(sources))
            .execute(&f.pool)
            .await
            .unwrap();
        assert!(f
            .context
            .compose(&f.scope, &f.fence, "revocable", q.clone())
            .await
            .is_err());
        assert_eq!(
            f.context
                .inspect(&f.scope, &f.fence, &pack.pack_id)
                .await
                .unwrap()["evidence_state"],
            "unavailable"
        );
        let exported = f
            .context
            .export_page(&f.scope, &f.fence, None)
            .await
            .unwrap();
        assert!(exported["packs"][0]["copy"].is_null());
    }
}
