use super::*;
use crate::memory::capture::AttestedSource;
use memory_protocol::memory::integration::{AttestedWorkspace, Observation};

fn workspace(f: &Setup) -> AttestedWorkspace {
    AttestedWorkspace {
        root: "/synthetic/owner/repo".into(),
        file_id: "1:2".into(),
        provider_session_id: "synthetic-provider-session".into(),
        transcript_roots: vec!["/synthetic/owner/transcripts".into()],
        source: AttestedSource {
            session_id: Uuid::new_v4(),
            observation: Observation {
                id: Uuid::new_v4(),
                repository_id: f.scope.repository_id.unwrap(),
                workspace_id: Uuid::new_v4(),
                host_id: f.host,
                commit_oid: Some("a".repeat(40)),
                branch_ref: None,
                dirty: false,
                source_sequence: 0,
            },
            agent: "codex".into(),
            client_version: 1,
            run_id: None,
            incarnation: Uuid::new_v4(),
            lineage: Uuid::new_v4(),
            excluded: false,
            internal: false,
        },
    }
}
fn copy(w: &AttestedWorkspace) -> AttestedWorkspace {
    serde_json::from_value(serde_json::to_value(w).unwrap()).unwrap()
}
async fn installed(f: &Setup) -> Uuid {
    let id = f
        .prepared()
        .await
        .request(Action::Install, f.revision().await, "workspace-install")
        .await
        .unwrap();
    f.prepared()
        .await
        .delivery(id, f.daemon)
        .await
        .unwrap()
        .credential
        .unwrap()
        .id
}

#[tokio::test]
async fn closed_bind_is_idempotent_and_observe_rebind_repair_preserves_agent_ownership() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = setup(true).await;
    let grant = installed(&f).await;
    let mut w = workspace(&f);
    let id = f
        .prepared()
        .await
        .bind_workspace(f.client, f.daemon, copy(&w))
        .await
        .unwrap();
    let baseline = durable(&f.pool).await;
    assert_eq!(
        f.prepared()
            .await
            .bind_workspace(f.client, f.daemon, copy(&w))
            .await
            .unwrap(),
        id
    );
    assert_eq!(durable(&f.pool).await, baseline);
    let owner: Uuid = sqlx::query_scalar("SELECT actor_id FROM memory_capture_sources WHERE id=$1")
        .bind(id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    let agent: Uuid = sqlx::query_scalar("SELECT actor_id FROM memory_facade_grants WHERE id=$1")
        .bind(grant)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(owner, agent);
    assert_ne!(owner, f.scope.actor_id);
    let native: Uuid =
        sqlx::query_scalar("SELECT session_id FROM memory_capture_sources WHERE id=$1")
            .bind(id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(native, w.source.session_id);
    assert_ne!(native.to_string(), w.provider_session_id);
    let old = w.source.observation.clone();
    w.source.observation.id = Uuid::new_v4();
    w.source.observation.source_sequence += 1;
    w.source.observation.dirty = true;
    f.prepared()
        .await
        .observe_workspace(f.client, f.daemon, id, w.source.observation.clone())
        .await
        .unwrap();
    let after_observe = durable(&f.pool).await;
    f.prepared()
        .await
        .observe_workspace(f.client, f.daemon, id, w.source.observation.clone())
        .await
        .unwrap();
    assert_eq!(durable(&f.pool).await, after_observe);
    let prior_map: Value = sqlx::query_scalar("SELECT workspaces FROM memory_clients WHERE id=$1")
        .bind(f.client)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(prior_map[&w.root]["observation_id"], json!(old.id));
    assert_eq!(
        f.prepared()
            .await
            .bind_workspace(f.client, f.daemon, copy(&w))
            .await
            .unwrap(),
        id
    );
    let command = f
        .prepared()
        .await
        .request(Action::Repair, f.revision().await, "workspace-repair")
        .await
        .unwrap();
    let delivered = f
        .prepared()
        .await
        .delivery(command, f.daemon)
        .await
        .unwrap();
    assert_eq!(delivered.workspaces[&w.root].source_id, id);
    assert_eq!(
        delivered.workspaces[&w.root].observation_id,
        w.source.observation.id
    );
    assert!(delivered.workspaces[&w.root].dirty);
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_capture_sources WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(count, 1);
    assert!(matches!(
        f.fleet
            .store
            .access(&f.scope, &f.fence, "remember", true)
            .await,
        Err(Error::Unavailable)
    ));
}

#[tokio::test]
async fn rejected_map_update_cannot_leave_a_source_or_partial_receipt() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = setup(true).await;
    installed(&f).await;
    let w = workspace(&f);
    let before = durable(&f.pool).await;
    // Fail AFTER the source insert in the same transaction. This specifically
    // covers the former three-transaction orphan-source window.
    sqlx::query("CREATE FUNCTION fixture_reject_workspace_map() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'synthetic workspace map rejection'; END $$")
        .execute(&f.pool).await.unwrap();
    sqlx::query("CREATE TRIGGER fixture_reject_workspace_map BEFORE UPDATE OF workspaces ON memory_clients FOR EACH ROW EXECUTE FUNCTION fixture_reject_workspace_map()")
        .execute(&f.pool).await.unwrap();
    assert!(f
        .prepared()
        .await
        .bind_workspace(f.client, f.daemon, copy(&w))
        .await
        .is_err());
    assert_eq!(durable(&f.pool).await, before);
    sqlx::query("DROP FUNCTION fixture_reject_workspace_map() CASCADE")
        .execute(&f.pool)
        .await
        .unwrap();
    let id = f
        .prepared()
        .await
        .bind_workspace(f.client, f.daemon, copy(&w))
        .await
        .unwrap();
    assert_eq!(
        f.prepared()
            .await
            .bind_workspace(f.client, f.daemon, w)
            .await
            .unwrap(),
        id
    );
}

#[tokio::test]
async fn stale_cross_home_and_changed_source_identity_are_denied_without_mutation() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = setup(true).await;
    installed(&f).await;
    let w = workspace(&f);
    let source = f
        .prepared()
        .await
        .bind_workspace(f.client, f.daemon, copy(&w))
        .await
        .unwrap();
    let before = durable(&f.pool).await;
    let mut bad = w.source.observation.clone();
    bad.id = Uuid::new_v4();
    assert!(matches!(
        f.prepared()
            .await
            .observe_workspace(f.client, f.daemon, source, bad)
            .await,
        Err(Error::Denied)
    ));
    let mut bad = w.source.observation.clone();
    bad.id = Uuid::new_v4();
    bad.source_sequence += 1;
    bad.host_id = Uuid::new_v4();
    assert!(matches!(
        f.prepared()
            .await
            .observe_workspace(f.client, f.daemon, source, bad)
            .await,
        Err(Error::Denied)
    ));
    assert!(matches!(
        f.prepared()
            .await
            .observe_workspace(
                f.client,
                Uuid::new_v4(),
                source,
                w.source.observation.clone()
            )
            .await,
        Err(Error::Denied)
    ));
    assert!(matches!(
        f.prepared()
            .await
            .observe_workspace(
                f.client,
                f.daemon,
                Uuid::new_v4(),
                w.source.observation.clone()
            )
            .await,
        Err(Error::Denied)
    ));
    for field in ["excluded", "internal", "client_version"] {
        let mut bad = copy(&w);
        match field {
            "excluded" => bad.source.excluded = true,
            "internal" => bad.source.internal = true,
            _ => bad.source.client_version += 1,
        }
        assert!(matches!(
            f.prepared()
                .await
                .bind_workspace(f.client, f.daemon, bad)
                .await,
            Err(Error::Conflict)
        ));
    }
    let mut bad = copy(&w);
    bad.source.observation.host_id = Uuid::new_v4();
    assert!(matches!(
        f.prepared()
            .await
            .bind_workspace(f.client, f.daemon, bad)
            .await,
        Err(Error::Denied)
    ));
    assert_eq!(durable(&f.pool).await, before);
}

#[tokio::test]
async fn owner_credential_cannot_be_relabelled_as_a_capture_agent() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = setup(true).await;
    installed(&f).await;
    sqlx::query("INSERT INTO memory_client_credentials(client_id,grant_id) VALUES($1,$2)")
        .bind(f.client)
        .bind(f.service.grant_id)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE memory_clients SET credential_id=$2 WHERE id=$1")
        .bind(f.client)
        .bind(f.service.grant_id)
        .execute(&f.pool)
        .await
        .unwrap();
    let before = durable(&f.pool).await;
    assert!(matches!(
        f.prepared()
            .await
            .bind_workspace(f.client, f.daemon, workspace(&f))
            .await,
        Err(Error::Denied)
    ));
    assert_eq!(durable(&f.pool).await, before);
}

#[tokio::test]
async fn expired_and_capability_stripped_agent_grants_cannot_register_sources() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = setup(true).await;
    let grant = installed(&f).await;
    sqlx::query("UPDATE memory_facade_grants SET capabilities=ARRAY['recall'],revision=revision+1 WHERE id=$1").bind(grant).execute(&f.pool).await.unwrap();
    let before = durable(&f.pool).await;
    assert!(matches!(
        f.prepared()
            .await
            .bind_workspace(f.client, f.daemon, workspace(&f))
            .await,
        Err(Error::Denied)
    ));
    assert_eq!(durable(&f.pool).await, before);
    sqlx::query("UPDATE memory_facade_grants SET capabilities=ARRAY['recall','remember'],revision=revision+1,expires_at=clock_timestamp()-interval '1 second' WHERE id=$1").bind(grant).execute(&f.pool).await.unwrap();
    let before = durable(&f.pool).await;
    assert!(matches!(
        f.prepared()
            .await
            .bind_workspace(f.client, f.daemon, workspace(&f))
            .await,
        Err(Error::Denied)
    ));
    assert_eq!(durable(&f.pool).await, before);
}

#[tokio::test]
async fn fenced_home_cannot_register_or_update_attested_sources() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let mut f = setup(true).await;
    installed(&f).await;
    let w = workspace(&f);
    let source = f
        .prepared()
        .await
        .bind_workspace(f.client, f.daemon, copy(&w))
        .await
        .unwrap();
    f.republish(Disposition::FencedOffline).await;
    let before = durable(&f.pool).await;
    assert!(matches!(
        f.prepared()
            .await
            .bind_workspace(f.client, f.daemon, copy(&w))
            .await,
        Err(Error::Denied)
    ));
    assert!(matches!(
        f.prepared()
            .await
            .observe_workspace(f.client, f.daemon, source, w.source.observation)
            .await,
        Err(Error::Denied)
    ));
    assert_eq!(durable(&f.pool).await, before);
}

#[tokio::test]
async fn rotation_preserves_source_identity_but_revoked_old_grant_cannot_reenter() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = setup(true).await;
    let old = installed(&f).await;
    let w = workspace(&f);
    let source = f
        .prepared()
        .await
        .bind_workspace(f.client, f.daemon, copy(&w))
        .await
        .unwrap();
    let command = f
        .prepared()
        .await
        .request(Action::Rotate, f.revision().await, "workspace-rotate")
        .await
        .unwrap();
    let current = f
        .prepared()
        .await
        .delivery(command, f.daemon)
        .await
        .unwrap()
        .credential
        .unwrap()
        .id;
    assert_ne!(old, current);
    assert_eq!(
        f.prepared()
            .await
            .bind_workspace(f.client, f.daemon, copy(&w))
            .await
            .unwrap(),
        source
    );
    let actual: Uuid =
        sqlx::query_scalar("SELECT actor_id FROM memory_capture_sources WHERE id=$1")
            .bind(source)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let expected: Uuid =
        sqlx::query_scalar("SELECT actor_id FROM memory_facade_grants WHERE id=$1")
            .bind(current)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(actual, expected);
    // A stale/restored client pointer cannot resurrect the revoked credential.
    sqlx::query("UPDATE memory_clients SET credential_id=$2 WHERE id=$1")
        .bind(f.client)
        .bind(old)
        .execute(&f.pool)
        .await
        .unwrap();
    let before = durable(&f.pool).await;
    assert!(matches!(
        f.prepared()
            .await
            .bind_workspace(f.client, f.daemon, copy(&w))
            .await,
        Err(Error::Denied)
    ));
    assert!(matches!(
        f.prepared()
            .await
            .observe_workspace(f.client, f.daemon, source, w.source.observation)
            .await,
        Err(Error::Denied)
    ));
    assert_eq!(durable(&f.pool).await, before);
}
