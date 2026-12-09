use super::*;
use crate::memory::clients::recall_policy::{authorize_composition, Configuration};
use crate::memory::{
    capture::{AttestedSource, Capture},
    domain::Observation,
};
use memory_protocol::memory::context::ComposeRequest;

fn config(f: &Fixture) -> Configuration {
    Configuration {
        standing_enabled: true,
        composition_enabled: true,
        host_id: f.host,
        max_bytes: 8000,
        max_tokens: 8000,
    }
}

async fn source(f: &Fixture) -> (Uuid, Observation, Uuid) {
    let observation = Observation {
        id: Uuid::new_v4(),
        repository_id: f.scope.repository_id.unwrap(),
        workspace_id: Uuid::new_v4(),
        host_id: f.host,
        commit_oid: Some("a".repeat(40)),
        branch_ref: None,
        dirty: false,
        source_sequence: 1,
    };
    let session = Uuid::new_v4();
    let id = Capture::new(f.fleet.store.clone())
        .register_attested(
            &f.scope,
            &f.fence,
            AttestedSource {
                session_id: session,
                observation: observation.clone(),
                agent: "codex".into(),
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
    (id, observation, session)
}

#[tokio::test]
async fn recall_policy_owner_revision_idempotency_and_rollback() {
    let f = fixture().await;
    let before = f.fleet.recall_policy(&f.scope, &f.fence).await.unwrap();
    assert_eq!(before["revision"], 1);
    assert_eq!(before["standing_enabled"], false);
    assert!(before["configuration"].is_null());
    let saved = f
        .fleet
        .configure_recall_policy(&f.scope, &f.fence, 1, "enable", config(&f))
        .await
        .unwrap();
    assert_eq!(saved["revision"], 2);
    assert!(saved["receipt_id"].is_string());
    assert_eq!(
        saved,
        f.fleet
            .configure_recall_policy(&f.scope, &f.fence, 1, "enable", config(&f))
            .await
            .unwrap()
    );
    assert!(matches!(
        f.fleet
            .configure_recall_policy(&f.scope, &f.fence, 1, "stale", config(&f))
            .await,
        Err(Error::Conflict)
    ));
    let mut changed = config(&f);
    changed.max_bytes = 9000;
    assert!(matches!(
        f.fleet
            .configure_recall_policy(&f.scope, &f.fence, 2, "budget", changed)
            .await,
        Err(Error::Invalid)
    ));
    let mut agent = f.scope.clone();
    agent.actor_kind = ActorKind::Agent;
    assert!(matches!(
        f.fleet
            .configure_recall_policy(&agent, &f.fence, 2, "agent", config(&f))
            .await,
        Err(Error::Denied)
    ));
    let mut foreign = config(&f);
    foreign.host_id = Uuid::new_v4();
    assert!(matches!(
        f.fleet
            .configure_recall_policy(&f.scope, &f.fence, 2, "foreign", foreign)
            .await,
        Err(Error::NotFound)
    ));
    let mut off = config(&f);
    off.standing_enabled = false;
    off.composition_enabled = false;
    assert!(matches!(
        f.fleet
            .configure_recall_policy(&f.scope, &f.fence, 1, "enable", off.clone())
            .await,
        Err(Error::Conflict)
    ));
    sqlx::query("UPDATE memory_clients SET revoked=true WHERE id=$1")
        .bind(f.client)
        .execute(&f.pool)
        .await
        .unwrap();
    let disabled = f
        .fleet
        .configure_recall_policy(&f.scope, &f.fence, 2, "disable", off)
        .await
        .unwrap();
    assert_eq!(disabled["revision"], 3);
    assert_eq!(disabled["standing_enabled"], false);
    let unchanged: (Vec<i64>,String,bool,i64) = sqlx::query_as("SELECT policy_epochs,mode,paused,permission_revision FROM memory_item_store_state WHERE binding_id=$1")
        .bind(f.scope.binding_id).fetch_one(&f.pool).await.unwrap();
    assert_eq!(unchanged, (vec![1, 1, 1], "learn".into(), false, 1));
}

#[tokio::test]
async fn recall_policy_attested_source_host_and_current_revision_gate() {
    let f = fixture().await;
    let (id, observation, session) = source(&f).await;
    let other = fixture().await;
    assert!(matches!(
        other
            .fleet
            .source_recall_policy(&other.scope, &other.fence, id)
            .await,
        Err(Error::NotFound)
    ));
    f.fleet
        .configure_recall_policy(&f.scope, &f.fence, 1, "enable", config(&f))
        .await
        .unwrap();
    let policy = f
        .fleet
        .source_recall_policy(&f.scope, &f.fence, id)
        .await
        .unwrap();
    assert_eq!(policy["recall_composition"]["mode"], "enabled");
    assert_eq!(policy["session_id"], json!(session));
    let q: ComposeRequest = serde_json::from_value(json!({"subject":{"kind":"free_text","text":"Prepare a plan","path_hints":[]},
        "repository":"fixture-project","max_tokens":8000,"source_id":id,"observation_id":observation.id,"session_id":session,
        "recall_composition":{"version":"memory.recall-composition/v1","max_bytes":8000,"policy_revision":2}})).unwrap();
    let mut a = f
        .fleet
        .store
        .access(&f.scope, &f.fence, "recall", false)
        .await
        .unwrap();
    authorize_composition(&mut a, &q).await.unwrap();
    let mut unnegotiated = q.clone();
    unnegotiated
        .recall_composition
        .as_mut()
        .unwrap()
        .policy_revision = None;
    assert!(matches!(
        authorize_composition(&mut a, &unnegotiated).await,
        Err(Error::Conflict)
    ));
    let mut oversized = q.clone();
    oversized.max_tokens = 8001;
    assert!(matches!(
        authorize_composition(&mut a, &oversized).await,
        Err(Error::Conflict)
    ));
    a.commit().await.unwrap();
    let mut off = config(&f);
    off.composition_enabled = false;
    f.fleet
        .configure_recall_policy(&f.scope, &f.fence, 2, "disable", off)
        .await
        .unwrap();
    let mut a = f
        .fleet
        .store
        .access(&f.scope, &f.fence, "recall", false)
        .await
        .unwrap();
    assert!(matches!(
        authorize_composition(&mut a, &q).await,
        Err(Error::Conflict)
    ));
    a.commit().await.unwrap();
    sqlx::query("UPDATE memory_capture_sources SET excluded=true WHERE id=$1")
        .bind(id)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(matches!(
        f.fleet.source_recall_policy(&f.scope, &f.fence, id).await,
        Err(Error::NotFound)
    ));
}
