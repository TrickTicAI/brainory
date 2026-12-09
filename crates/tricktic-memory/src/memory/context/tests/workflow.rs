use super::*;
#[tokio::test]
async fn returned_pack_replays_without_extending_ttl_and_missing_adapter_abstains() {
    let f = fixture().await;
    let q = f.request();
    let pack = f
        .context
        .compose(&f.scope, &f.fence, "fixture-key", q.clone())
        .await
        .unwrap();
    assert_eq!(pack.schema_version, "task-context-pack/v1");
    assert!(pack.budget.used_tokens <= pack.budget.max_tokens);
    assert_eq!(
        pack.sections.code_anchors.status,
        TaskContextSectionStatus::Unavailable
    );
    let again = f
        .context
        .compose(&f.scope, &f.fence, "fixture-key", q.clone())
        .await
        .unwrap();
    assert_eq!(pack, again);
    let mut changed = q.clone();
    changed.max_tokens = 100;
    assert_eq!(
        f.context
            .compose(&f.scope, &f.fence, "fixture-key", changed)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    let mut task = q;
    task.subject = TaskContextSubject::Task {
        task_id: "task_legacy".into(),
        path_hints: vec![],
    };
    assert_eq!(
        f.context
            .compose(&f.scope, &f.fence, "task", task.clone())
            .await
            .unwrap_err(),
        Error::Unavailable
    );
    let source = SourceRef {
        family: "context_adapters".into(),
        id: Uuid::new_v4().to_string(),
        revision: 1,
        lineage: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
    };
    let refs = [
        ("run", "run_original"),
        ("profile", "profile_original"),
        ("task", "task_legacy"),
        ("intake", "original-intake"),
        ("crm_call", "original-call"),
    ]
    .into_iter()
    .map(|(kind, id)| ExternalReference {
        origin_system: "metrix".into(),
        object_type: kind.into(),
        object_id: id.into(),
        unavailable_reason: Some("companion_unavailable".into()),
    })
    .collect::<Vec<_>>();
    f.context
        .register_adapter(
            &f.scope,
            &f.fence,
            source,
            "normal",
            AdapterSnapshot {
                subject_kind: "task".into(),
                subject_id: "task_legacy".into(),
                query: "Fixture context".into(),
                paths: vec![],
                external_references: refs.clone(),
                history: vec![],
            },
        )
        .await
        .unwrap();
    let pack = f
        .context
        .compose(&f.scope, &f.fence, "task", task)
        .await
        .unwrap();
    let detail = f
        .context
        .inspect(&f.scope, &f.fence, &pack.pack_id)
        .await
        .unwrap();
    assert_eq!(detail["legacy_references"], json!(refs));
}
#[tokio::test]
async fn delivery_and_first_mutation_are_ordered_and_read_only_never_learns() {
    let f = fixture().await;
    let o = f.observation();
    let source = f.source(o.clone()).await;
    let mut q = f.request();
    q.source_id = Some(source);
    q.observation_id = Some(o.id);
    let pack = f
        .context
        .compose(&f.scope, &f.fence, "launch", q)
        .await
        .unwrap();
    let request = DeliveryRequest {
        pack_id: pack.pack_id.clone(),
        source_id: source,
        observation_id: o.id,
        surface: "managed_launch".into(),
        sequence: 1,
    };
    let receipt = f
        .context
        .deliver(&f.scope, &f.fence, request.clone())
        .await
        .unwrap();
    assert_eq!(
        receipt,
        f.context
            .deliver(&f.scope, &f.fence, request)
            .await
            .unwrap()
    );
    let evidence = ReadyEvidence {
        pack_id: pack.pack_id,
        delivery_id: receipt["receipt_id"].as_str().unwrap().parse().unwrap(),
        source_id: source,
        observation_id: o.id,
        transcript_complete_through_first_edit: true,
        events: vec![
            ReadyEvent {
                sequence: 3,
                kind: "mutation".into(),
                tool_name: "apply_patch".into(),
                target: Some("src/fixture.rs".into()),
            },
            ReadyEvent {
                sequence: 2,
                kind: "read".into(),
                tool_name: "Read".into(),
                target: None,
            },
        ],
        handoff_id: None,
    };
    let result = f
        .context
        .evidence(&f.scope, &f.fence, evidence.clone())
        .await
        .unwrap();
    assert_eq!(result["eligible"], true);
    assert_eq!(result["learning_feedback"], false);
    let mut duplicate = evidence;
    duplicate.events.push(duplicate.events[0].clone());
    assert_eq!(
        f.context
            .evidence(&f.scope, &f.fence, duplicate)
            .await
            .unwrap_err(),
        Error::Invalid
    );
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_item_versions WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
}
#[tokio::test]
async fn incomplete_evidence_never_manufactures_task_ready_success() {
    let f = fixture().await;
    let o = f.observation();
    let source = f.source(o.clone()).await;
    let mut q = f.request();
    q.source_id = Some(source);
    q.observation_id = Some(o.id);
    let pack = f
        .context
        .compose(&f.scope, &f.fence, "incomplete", q)
        .await
        .unwrap();
    let receipt = f
        .context
        .deliver(
            &f.scope,
            &f.fence,
            DeliveryRequest {
                pack_id: pack.pack_id.clone(),
                source_id: source,
                observation_id: o.id,
                surface: "prompt".into(),
                sequence: 9,
            },
        )
        .await
        .unwrap();
    let result = f
        .context
        .evidence(
            &f.scope,
            &f.fence,
            ReadyEvidence {
                pack_id: pack.pack_id,
                delivery_id: receipt["receipt_id"].as_str().unwrap().parse().unwrap(),
                source_id: source,
                observation_id: o.id,
                events: vec![ReadyEvent {
                    sequence: 8,
                    kind: "mutation".into(),
                    tool_name: "Edit".into(),
                    target: None,
                }],
                transcript_complete_through_first_edit: false,
                handoff_id: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(result["eligible"], false);
}

#[tokio::test]
async fn proactive_surfaces_keep_bounded_budget_and_require_observed_delivery() {
    let f = fixture().await;
    let mut record = f.record.clone();
    record.title = "Fixture context".into();
    record.summary = "Fixture context helpful repeated work.".into();
    f.import(vec![record]).await;
    let o = f.observation();
    let source = f.source(o.clone()).await;
    let value = crate::memory::proactive::surface(
        &f.context,
        &f.scope,
        &f.fence,
        "proactive",
        ProactiveRequest {
            text: Some("Fixture context".into()),
            source_id: Some(source),
            observation_id: Some(o.id),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(!value["surfaced"].as_array().unwrap().is_empty());
    assert!(value["budget"]["used_chars"].as_u64().unwrap() <= 1500);
    assert_eq!(value["requires_delivery_receipt"], true);
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_context_deliveries WHERE source_id=$1")
            .bind(source)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
    let receipt = f
        .context
        .deliver(
            &f.scope,
            &f.fence,
            DeliveryRequest {
                pack_id: value["pack_id"].as_str().unwrap().into(),
                source_id: source,
                observation_id: o.id,
                surface: "proactive".into(),
                sequence: 3,
            },
        )
        .await
        .unwrap();
    assert_eq!(receipt["surface"], "proactive");
}

#[tokio::test]
async fn parallel_same_key_composers_converge_on_one_retained_pack() {
    let f = fixture().await;
    let q = f.request();
    let (a, b) = tokio::join!(
        f.context
            .compose(&f.scope, &f.fence, "parallel-retry", q.clone()),
        f.context.compose(&f.scope, &f.fence, "parallel-retry", q)
    );
    assert_eq!(a.unwrap(), b.unwrap());
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_context_packs WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(count, 1);
}
