use super::*;
use crate::memory::operational::{Host, NewDefinition, ObservationResult, Operational};
async fn operational_fixture() -> Fixture {
    let mut f = empty_fixture().await;
    f.scope.capabilities.extend([
        "memory.manage_clients".into(),
        "memory.resolve_pointer".into(),
    ]);
    sqlx::query("UPDATE memory_facade_grants SET capabilities=$2 WHERE id=$1")
        .bind(f.grant)
        .bind(&f.scope.capabilities)
        .execute(&f.pool)
        .await
        .unwrap();
    f
}
#[tokio::test]
async fn pointer_commands_recheck_item_and_host_revisions_and_preserve_repair_history() {
    let f = operational_fixture().await;
    let op = Operational::new(f.store.clone());
    let host = Host {
        host_id: Uuid::new_v4(),
        repository_id: f.scope.repository_id.unwrap(),
        workspace_id: Uuid::new_v4(),
        observation_id: Uuid::new_v4(),
        resolver_actor_id: f.scope.actor_id,
        root: "/synthetic/root".into(),
    };
    op.allow_host(&f.scope, &f.fence, host.clone())
        .await
        .unwrap();
    let definition = json!({"host_id":host.host_id,"repository_id":host.repository_id,"workspace_id":host.workspace_id,"observation_id":host.observation_id,"targets":[{"path":"docs/guide.md","expected_type":"file"}]});
    let create = NewDefinition {
        title: "Synthetic pointer".into(),
        content: "Synthetic pointer to documentation".into(),
        summary: "Synthetic guide".into(),
        sensitivity: "normal".into(),
        definition: definition.clone(),
        applicability: Applicability::Project {
            repository_id: host.repository_id,
        },
    };
    let result = op
        .create(
            &f.scope,
            &f.fence,
            "create-pointer",
            "pointer",
            create.clone(),
        )
        .await
        .unwrap();
    assert_eq!(
        result,
        op.create(&f.scope, &f.fence, "create-pointer", "pointer", create)
            .await
            .unwrap()
    );
    let id = result["item_id"].as_str().unwrap();
    assert!(f
        .retrieval
        .recall(&f.scope, &f.fence, query(), false)
        .await
        .unwrap()["items"]
        .as_array()
        .unwrap()
        .is_empty());
    let command = op
        .validate_pointer(&f.scope, &f.fence, id, "validate", 1)
        .await
        .unwrap();
    let command: Uuid = serde_json::from_value(command["command_id"].clone()).unwrap();
    assert_eq!(
        op.commands(&f.scope, &f.fence).await.unwrap()["commands"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let observations = vec![ObservationResult {
        path: "docs/guide.md".into(),
        state: "matched".into(),
    }];
    op.complete(&f.scope, &f.fence, command, observations.clone())
        .await
        .unwrap();
    use crate::memory::{evidence::Evidence, jobs::family::Family};
    let portable = Evidence::new(f.store.clone(), true)
        .export_page(&f.scope, &f.fence, None)
        .await
        .unwrap();
    assert!(portable["rows"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["kind"] == "pointer_command"));
    assert!(!portable.to_string().contains("/synthetic/root"));
    assert_eq!(
        f.retrieval
            .recall(&f.scope, &f.fence, query(), false)
            .await
            .unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let next = op
        .repair(&f.scope, &f.fence, id, "repair", 1, definition)
        .await
        .unwrap();
    assert_eq!(next["revision"], 2);
    assert_eq!(
        op.complete(&f.scope, &f.fence, command, observations)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    let before = f.store.detail(&f.scope, &f.fence, id).await.unwrap();
    assert_eq!(before.successor_id.as_deref(), next["item_id"].as_str());
    assert!(before.recorded_until.is_some());
    let second = next["item_id"].as_str().unwrap();
    let pending = op
        .validate_pointer(&f.scope, &f.fence, second, "validate2", 2)
        .await
        .unwrap();
    op.allow_host(&f.scope, &f.fence, host.clone())
        .await
        .unwrap();
    assert_eq!(
        op.commands(&f.scope, &f.fence).await.unwrap()["commands"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "unchanged enrollment is idempotent"
    );
    let mut changed = host;
    changed.root = "/synthetic/other-root".into();
    op.allow_host(&f.scope, &f.fence, changed).await.unwrap();
    assert!(op.commands(&f.scope, &f.fence).await.unwrap()["commands"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        op.complete(
            &f.scope,
            &f.fence,
            serde_json::from_value(pending["command_id"].clone()).unwrap(),
            vec![ObservationResult {
                path: "docs/guide.md".into(),
                state: "matched".into()
            }]
        )
        .await
        .unwrap_err(),
        Error::Conflict
    );
}
#[tokio::test]
async fn procedures_count_exact_revision_outcomes_and_expired_references_abstain() {
    let f = operational_fixture().await;
    let op = Operational::new(f.store.clone());
    op.reference(&f.scope, &f.fence, "workflow", "res_fixture", "rev-1", true)
        .await
        .unwrap();
    let result=op.create(&f.scope,&f.fence,"procedure","procedural",NewDefinition{title:"Synthetic procedure".into(),content:"Synthetic procedure for validation".into(),summary:"Synthetic verification".into(),sensitivity:"normal".into(),applicability:Applicability::Project{repository_id:f.scope.repository_id.unwrap()},definition:json!({"reference_kind":"workflow","reference_id":"res_fixture","reference_revision":"rev-1","steps":["Inspect fixture","Run fixture verification"],"success_criteria":["Fixture passes"]})}).await.unwrap();
    let id = result["item_id"].as_str().unwrap();
    let outcome = op
        .outcome(
            &f.scope,
            &f.fence,
            id,
            "observed-1",
            1,
            "success",
            json!({"fixture":"passed"}),
        )
        .await
        .unwrap();
    assert_eq!(
        outcome,
        op.outcome(
            &f.scope,
            &f.fence,
            id,
            "observed-1",
            1,
            "success",
            json!({"fixture":"passed"})
        )
        .await
        .unwrap()
    );
    let list = op.list(&f.scope, &f.fence, "procedural").await.unwrap();
    assert_eq!(list["items"][0]["operational"]["successful_outcomes"], 1);
    op.reference(&f.scope, &f.fence, "workflow", "res_fixture", "rev-2", true)
        .await
        .unwrap();
    assert!(f
        .retrieval
        .recall(&f.scope, &f.fence, query(), false)
        .await
        .unwrap()["items"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        op.outcome(
            &f.scope,
            &f.fence,
            id,
            "observed-2",
            1,
            "success",
            json!({})
        )
        .await
        .unwrap_err(),
        Error::Denied
    );
}
