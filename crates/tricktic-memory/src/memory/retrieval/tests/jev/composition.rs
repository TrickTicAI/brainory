use super::*;
use memory_protocol::memory::context::*;
#[tokio::test]
async fn integrated_jev_preserves_original_caveat_and_applies_typed_exclusion() {
    let (mut f, selector, recorded, config, _) = setup().await;
    f.scope.capabilities.push("remember".into());
    sqlx::query("UPDATE memory_facade_grants SET capabilities=$2 WHERE id=$1")
        .bind(f.grant)
        .bind(&f.scope.capabilities)
        .execute(&f.pool)
        .await
        .unwrap();
    let cases: Value = serde_json::from_str(include_str!(
        "../../../../../../../scripts/dev/memory-evaluation/mem132-cases.json"
    ))
    .unwrap();
    let case = cases["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "jev-caveat")
        .unwrap();
    let mut r = evidence(
        &f,
        "mem_mem132_jev",
        case["session_a"][0]["text"].as_str().unwrap(),
    );
    r.title = "Bramble catalog snapshots".into();
    import(&f, vec![version(r.clone())]).await.unwrap();
    selector
        .configure(&f.scope, &f.fence, 0, config)
        .await
        .unwrap();
    let observation = crate::memory::domain::Observation {
        id: Uuid::new_v4(),
        repository_id: f.scope.repository_id.unwrap(),
        workspace_id: Uuid::new_v4(),
        host_id: Uuid::new_v4(),
        commit_oid: None,
        branch_ref: None,
        dirty: false,
        source_sequence: 1,
    };
    let session = Uuid::new_v4();
    let source = crate::memory::capture::Capture::new(f.store.clone())
        .register_attested(
            &f.scope,
            &f.fence,
            crate::memory::capture::AttestedSource {
                session_id: session,
                observation: observation.clone(),
                agent: "claude".into(),
                client_version: 1,
                run_id: None,
                incarnation: Uuid::new_v4(),
                lineage: Uuid::new_v4(),
                excluded: false,
                internal: false,
            },
        )
        .await
        .unwrap();
    let context = crate::memory::context::Context {
        store: f.store.clone(),
        retrieval: f.retrieval.clone(),
        bounded: None,
    };
    let mut q:ComposeRequest=serde_json::from_value(json!({"subject":{"kind":"free_text","text":case["session_b_task"]},
        "repository":f.scope.upstream_project_id,"max_tokens":8000,"source_id":source,"observation_id":observation.id,"session_id":session,"automatic":true,
        "bounded_recall":{"task_id":Uuid::new_v4(),"sequence":1,"trigger":"task_start"},
        "recall_composition":{"version":RECALL_COMPOSITION_VERSION,"max_bytes":8000}})).unwrap();
    *recorded.choice.lock().unwrap() = "exclude".into();
    let excluded = context
        .compose(&f.scope, &f.fence, "exclude", q.clone())
        .await
        .unwrap()
        .recall_composition
        .unwrap();
    assert!(!excluded["text"]
        .as_str()
        .unwrap()
        .contains("resurrect withdrawn listings"));
    assert!(
        recorded.seen.lock().unwrap().contains(&r.id),
        "actual authorized candidate lookup"
    );
    *recorded.choice.lock().unwrap() = "include".into();
    q.bounded_recall.as_mut().unwrap().sequence = 2;
    q.bounded_recall.as_mut().unwrap().task_id = Uuid::new_v4();
    let included = context
        .compose(&f.scope, &f.fence, "include", q)
        .await
        .unwrap()
        .recall_composition
        .unwrap();
    assert!(included["text"].as_str().unwrap().contains(&r.content));
    assert_eq!(included["memory_item_ids"], json!([r.id]));
    assert_eq!(included["stages"]["jev"]["state"], "decided");
}
