use super::*;
#[tokio::test]
async fn pause_scrubs_queued_and_claimed_payloads_without_resume() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let r = f.worker.submit(request(&f)).await.unwrap();
    let c = f.worker.claim().await.unwrap().unwrap();
    sqlx::query("UPDATE memory_item_store_state SET paused=true,policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    assert!(f.worker.execute(c).await.is_err());
    let (state, payload, reference): (String, Option<Value>, Option<Value>) =
        sqlx::query_as("SELECT state,payload,reference FROM memory_jobs WHERE id=$1")
            .bind(r.id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(state, "cancelled");
    assert!(payload.is_none() && reference.is_none());
    sqlx::query("UPDATE memory_item_store_state SET paused=false,policy_epochs=ARRAY[3,1,1] WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    assert!(f.worker.claim().await.unwrap().is_none());
}
#[tokio::test]
async fn revoke_and_restore_barrier_deny_pending_work() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let r = f.worker.submit(request(&f)).await.unwrap();
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(f.grant)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(!f.worker.run_one().await.unwrap());
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT state FROM memory_jobs WHERE id=$1")
            .bind(r.id)
            .fetch_one(&f.pool)
            .await
            .unwrap(),
        "cancelled"
    );
    let g = fixture().await;
    g.worker.submit(request(&g)).await.unwrap();
    sqlx::query("UPDATE memory_item_store_state SET restore_ready=false WHERE binding_id=$1")
        .bind(g.scope.binding_id)
        .execute(&g.pool)
        .await
        .unwrap();
    assert!(g.worker.claim().await.unwrap().is_none());
}
#[tokio::test]
async fn cancellation_is_idempotent_and_late_claim_cannot_commit() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let r = f.worker.submit(request(&f)).await.unwrap();
    let c = f.worker.claim().await.unwrap().unwrap();
    let r = f.worker.status(&f.scope, &f.fence, r.id).await.unwrap();
    let cancelled = f
        .worker
        .cancel(&f.scope, &f.fence, r.id, r.revision)
        .await
        .unwrap();
    assert_eq!(
        cancelled,
        f.worker
            .cancel(&f.scope, &f.fence, r.id, r.revision)
            .await
            .unwrap()
    );
    assert!(f.worker.execute(c).await.is_err());
    assert!(f
        .worker
        .retry(&f.scope, &f.fence, r.id, cancelled.revision)
        .await
        .is_err());
}
#[tokio::test]
async fn erasure_scrubs_all_owned_copies_and_keeps_safe_progress() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    use family::Family;
    let f = fixture().await;
    let r = f.worker.submit(request(&f)).await.unwrap();
    let job = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id,source_incarnation) VALUES($1,$2,$3,1,$4,$5)").bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(job).bind(f.record.lineage_id).bind(f.source).execute(&f.pool).await.unwrap();
    assert!(f.worker.erase_batch(&f.scope, &f.fence, job).await.unwrap());
    assert!(f
        .worker
        .verify_absent(&f.scope, &f.fence, job)
        .await
        .unwrap());
    assert_eq!(
        f.worker
            .status(&f.scope, &f.fence, r.id)
            .await
            .unwrap()
            .state,
        "cancelled"
    );
    let page = f
        .worker
        .export_page(&f.scope, &f.fence, None)
        .await
        .unwrap();
    assert!(!page.to_string().contains("owned queued payload"));
    assert!(family::Registry::default()
        .require(&["D9.jobs", "D7.replay"])
        .is_err());
    assert!(!f.worker.run_one().await.unwrap());
}
#[tokio::test]
async fn cross_actor_source_incarnation_and_policy_cannot_be_forged() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let mut s = request(&f);
    s.reference.scope.actor_id = Uuid::new_v4();
    assert!(f.worker.submit(s).await.is_err());
    let mut s = request(&f);
    s.reference.sources[0].incarnation = Uuid::new_v4();
    assert_eq!(f.worker.submit(s).await.unwrap_err(), Error::Denied);
    let mut s = request(&f);
    s.reference.fence.policy_epochs = vec![99];
    assert_eq!(f.worker.submit(s).await.unwrap_err(), Error::Conflict);
    let mut s = request(&f);
    s.reference.sources[0].family = "unsupported".into();
    assert_eq!(f.worker.submit(s).await.unwrap_err(), Error::Unavailable);
    let r = f.worker.submit(request(&f)).await.unwrap();
    let mut stranger = f.scope.clone();
    stranger.actor_id = Uuid::new_v4();
    assert!(f.worker.status(&stranger, &f.fence, r.id).await.is_err());
}
#[tokio::test]
async fn read_only_and_off_cannot_admit_learning() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    for mode in ["read_only", "off"] {
        sqlx::query("UPDATE memory_item_store_state SET mode=$2,policy_epochs=ARRAY[policy_epochs[1]+1,1,1] WHERE binding_id=$1")
            .bind(f.scope.binding_id)
            .bind(mode)
            .execute(&f.pool)
            .await
            .unwrap();
        let mut s = request(&f);
        s.reference.fence.policy_epochs = vec![if mode == "off" { 3 } else { 2 }, 1, 1];
        s.reference.fence.mode = if mode == "off" {
            Mode::Off
        } else {
            Mode::ReadOnly
        };
        assert_eq!(f.worker.submit(s).await.unwrap_err(), Error::Denied);
    }
}
#[tokio::test]
async fn real_item_erasure_fences_worker_commit() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    use crate::memory::store::items::{family::Selector, Confirmation};
    let f = fixture().await;
    let r = f.worker.submit(request(&f)).await.unwrap();
    let c = f.worker.claim().await.unwrap().unwrap();
    let selector = Selector::Item {
        id: f.record.id.clone(),
    };
    let p = f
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
                preview_id: p.id,
                digest: p.digest,
            },
            Uuid::new_v4(),
            1,
        )
        .await
        .unwrap();
    assert!(f.worker.execute(c).await.is_err());
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT state FROM memory_jobs WHERE id=$1")
            .bind(r.id)
            .fetch_one(&f.pool)
            .await
            .unwrap(),
        "cancelled"
    );
}
#[tokio::test]
async fn owned_adapter_status_cancel_and_stale_retry_are_safe() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    use memory_protocol::memory::{Dispatch, ADAPTER_VERSION};
    let f = fixture().await;
    let r = f.worker.submit(request(&f)).await.unwrap();
    let d = Dispatch {
        contract_version: ADAPTER_VERSION.into(),
        request_id: Uuid::new_v4(),
        scope: f.scope.clone(),
        fence: f.fence.clone(),
        method: "GET".into(),
        path: format!("/jobs/{}", r.id),
        query: None,
        body: Value::Null,
        idempotency_key: None,
        expected_revision: None,
        stream_cursor: None,
    };
    assert_eq!(f.worker.dispatch(d.clone()).await.status, 200);
    let mut mutation = d.clone();
    mutation.method = "POST".into();
    mutation.path.push_str("/cancel");
    mutation.expected_revision = Some(r.revision.to_string());
    mutation.idempotency_key = Some(Uuid::new_v4().to_string());
    let reply = f.worker.dispatch(mutation.clone()).await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.body["state"], "cancelled");
    assert_eq!(f.worker.dispatch(mutation).await.status, 200);
    let mut other = d;
    other.scope.actor_id = Uuid::new_v4();
    assert_eq!(f.worker.dispatch(other).await.status, 404);
}
#[tokio::test]
async fn workspace_observation_is_rechecked_before_admission() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let mut f = fixture().await;
    let workspace = Uuid::new_v4();
    let observation = Uuid::new_v4();
    f.record.id = "workspace-item".into();
    f.record.lineage_id = Uuid::new_v4();
    f.record.applicability = Applicability::Workspace {
        observation: Observation {
            id: observation,
            repository_id: f.scope.repository_id.unwrap(),
            workspace_id: workspace,
            host_id: Uuid::new_v4(),
            commit_oid: None,
            branch_ref: None,
            dirty: false,
            source_sequence: 1,
        },
    };
    f.record.provenance_completeness = Completeness::Verified;
    let mut v = version(f.record.clone());
    f.source = v.sources[0].incarnation_id;
    v.sources[0].id = "workspace-source".into();
    f.store
        .import_fixture(
            &f.scope,
            &f.fence,
            FixturePage {
                schema: FIXTURE_SCHEMA.into(),
                source_revision: SOURCE_REVISION.into(),
                snapshot_revision: 1,
                deletion_watermark: 0,
                items: vec![v],
                erased: vec![],
                next_after: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        f.worker.submit(request(&f)).await.unwrap_err(),
        Error::Denied
    );
    let mut s = request(&f);
    s.reference.workspace_id = Some(workspace);
    s.reference.observation_id = Some(observation);
    assert!(f.worker.submit(s).await.is_ok());
}
