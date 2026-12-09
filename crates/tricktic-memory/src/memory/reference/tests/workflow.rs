use super::*;
use memory_protocol::memory::{Dispatch, ADAPTER_VERSION};
#[tokio::test]
async fn atomic_publication_keeps_old_snapshot_through_interruption_and_tracks_both_refs() {
    if skip() {
        return;
    }
    let f = fixture().await;
    let id = f.queue().await;
    f.finish(id).await;
    let initial = f.refs.status(&f.scope, &f.fence).await.unwrap();
    assert_eq!(initial["freshness"], "partial");
    assert_eq!(initial["workspace_applicability"], "unverified");
    let path = f.root.path().join("repo");
    git_cmd(&path, &["switch", "board"]);
    for n in 2..190 {
        write(&path,&format!("orchestration/board/RS-{n}.md"),&format!("---\nid: RS-{n}\ntitle: Synthetic card {n}\nstatus: backlog\n---\n## Owns these paths\n- crates/fixture\n"));
    }
    git_cmd(&path, &["add", "."]);
    git_cmd(&path, &["commit", "-m", "More board-only references"]);
    let job = f.queue().await;
    let stale = f.refs.status(&f.scope, &f.fence).await.unwrap();
    assert_eq!(stale["freshness"], "stale");
    assert_eq!(stale["snapshot_id"], initial["snapshot_id"]);
    assert_eq!(
        stale["indexed_commits"]["main"],
        stale["observed_commits"]["main"]
    );
    assert_ne!(
        stale["indexed_commits"]["board"],
        stale["observed_commits"]["board"]
    );
    f.worker.run_one().await.unwrap();
    let during = f.refs.status(&f.scope, &f.fence).await.unwrap();
    assert_eq!(during["snapshot_id"], initial["snapshot_id"]);
    assert_eq!(
        f.worker
            .status(&f.scope, &f.fence, job)
            .await
            .unwrap()
            .state,
        "queued"
    );
    let current = f.worker.status(&f.scope, &f.fence, job).await.unwrap();
    f.worker
        .cancel(&f.scope, &f.fence, job, current.revision)
        .await
        .unwrap();
    assert_eq!(
        f.refs.status(&f.scope, &f.fence).await.unwrap()["snapshot_id"],
        initial["snapshot_id"]
    );
    let retry = f.queue().await;
    f.finish(retry).await;
    let published = f.refs.status(&f.scope, &f.fence).await.unwrap();
    assert_ne!(published["snapshot_id"], initial["snapshot_id"]);
    assert_eq!(published["indexed_commits"], published["observed_commits"]);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM memory_reference_snapshots WHERE published"
        )
        .fetch_one(&f.pool)
        .await
        .unwrap(),
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM memory_item_versions")
            .fetch_one(&f.pool)
            .await
            .unwrap(),
        0
    );
    f.pool.close().await;
}
#[tokio::test]
async fn authenticated_adapter_refresh_inspection_pagination_and_policy_fences() {
    if skip() {
        return;
    }
    let f = fixture().await;
    let mut r = Dispatch {
        contract_version: ADAPTER_VERSION.into(),
        request_id: Uuid::new_v4(),
        scope: f.scope.clone(),
        fence: f.fence.clone(),
        method: "POST".into(),
        path: "/api/v1/memory/references/refresh".into(),
        query: None,
        body: json!({}),
        idempotency_key: Some(Uuid::new_v4().to_string()),
        expected_revision: Some("1".into()),
        stream_cursor: None,
    };
    assert!(matches!(
        f.refs.dispatch(r.clone()).await,
        Err(Error::Unavailable)
    ));
    let reply = f
        .refs
        .dispatch_with_worker(r.clone(), Some((&f.worker, &f.checkout)))
        .await
        .unwrap();
    assert_eq!(reply.status, 202);
    f.finish(reply.receipt_id.unwrap()).await;
    let duplicate = f
        .refs
        .dispatch_with_worker(r.clone(), Some((&f.worker, &f.checkout)))
        .await
        .unwrap();
    assert_eq!(duplicate.receipt_id, reply.receipt_id);
    let path = f.root.path().join("repo");
    write(
        &path,
        "docs/decisions/002-next.md",
        "# ADR 002: Next\n\nSynthetic next source.",
    );
    git_cmd(&path, &["add", "."]);
    git_cmd(&path, &["commit", "-m", "Refs advanced during reply loss"]);
    let duplicate = f
        .refs
        .dispatch_with_worker(r.clone(), Some((&f.worker, &f.checkout)))
        .await
        .unwrap();
    assert_eq!(
        duplicate.receipt_id, reply.receipt_id,
        "identical retry recovers pinned original work after refs advance"
    );
    r.method = "GET".into();
    r.path = "/api/memory/v1/references/status".into();
    r.body = Value::Null;
    let status = f.refs.store.dispatch(r.clone()).await.unwrap().body;
    assert_eq!(
        status["refresh_available"], false,
        "read-only composition has no refresh worker"
    );
    assert_eq!(
        f.refs
            .dispatch_with_worker(r.clone(), Some((&f.worker, &f.checkout)))
            .await
            .unwrap()
            .body["refresh_available"],
        true
    );
    r.path = "/api/v1/memory/references/entries".into();
    r.query = Some(format!(
        "snapshot_id={}&snapshot_revision={}",
        status["snapshot_id"].as_str().unwrap(),
        status["snapshot_revision"]
    ));
    let page = f.refs.store.dispatch(r.clone()).await.unwrap().body;
    assert!(!page["entries"].as_array().unwrap().is_empty());
    let saved = r.clone();
    r.scope.actor_id = Uuid::new_v4();
    assert!(f.refs.store.dispatch(r).await.is_err());
    r = saved.clone();
    r.query = Some("snapshot_id=invalid".into());
    assert!(f.refs.store.dispatch(r).await.is_err());
    sqlx::query("UPDATE memory_item_store_state SET mode='off',policy_epochs=ARRAY[2,2,2] WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    assert!(f.refs.store.dispatch(saved.clone()).await.is_err());
    let mut off = saved.clone();
    off.fence.mode = Mode::Off;
    off.fence.policy_epochs = vec![2, 2, 2];
    assert!(matches!(
        f.refs.store.dispatch(off).await,
        Err(Error::Denied)
    ));
    sqlx::query("UPDATE memory_item_store_state SET mode='read_only',policy_epochs=ARRAY[3,3,3] WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    let mut readonly = saved;
    readonly.fence.mode = Mode::ReadOnly;
    readonly.fence.policy_epochs = vec![3, 3, 3];
    assert!(f.refs.store.dispatch(readonly.clone()).await.is_ok());
    readonly.method = "POST".into();
    readonly.path = "/api/v1/memory/references/refresh".into();
    readonly.query = None;
    readonly.body = json!({});
    assert!(matches!(
        f.refs
            .dispatch_with_worker(readonly, Some((&f.worker, &f.checkout)))
            .await,
        Err(Error::Denied)
    ));
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[4,4,4] WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    let mut current = f.fence.clone();
    current.policy_epochs = vec![4, 4, 4];
    sqlx::query(
        "UPDATE memory_reference_sources SET observed_at=clock_timestamp()-interval '121 seconds'",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    assert_eq!(
        f.refs.status(&f.scope, &current).await.unwrap()["freshness"],
        "stale"
    );
    std::fs::rename(path.join(".git"), path.join("saved.git")).unwrap();
    std::fs::create_dir(path.join(".git")).unwrap();
    assert!(f
        .refs
        .observe(&f.scope, &current, &f.checkout)
        .await
        .is_err());
    assert_eq!(
        f.refs.status(&f.scope, &current).await.unwrap()["freshness"],
        "unavailable"
    );
    f.pool.close().await;
}

#[tokio::test]
async fn standalone_repository_rename_delete_refresh_and_context_revocation_journey() {
    if skip() {
        return;
    }
    use crate::memory::context::Context;
    use memory_protocol::memory::context::*;
    let mut f = fixture().await;
    let path = f.root.path().join("repo");
    write(
        &path,
        "crates/memory-protocol/src/context.rs",
        "pub struct ContextContract { pub id: String }\n",
    );
    write(
        &path,
        "crates/tricktic-memory/src/memory/service/mod.rs",
        "pub fn router() { Router::new().route(\"/context-pack\", post(compose)) }\n",
    );
    write(&path, "docs/specs/personal.md", "# Personal contract\n\nUse disposable databases; never run integration tests on a live database.\n");
    git_cmd(&path, &["add", "."]);
    git_cmd(&path, &["commit", "-m", "Standalone synthetic contracts"]);
    let first = f.queue().await;
    f.finish(first).await;
    let rows: Vec<Value> = sqlx::query_scalar(
        "SELECT payload FROM memory_reference_entries WHERE snapshot_id=$1 AND kind='row'",
    )
    .bind(first)
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert!(rows.iter().any(|r| r["title"] == "ContextContract"));
    assert!(rows.iter().any(|r| r["source_ref"]
        .as_str()
        .is_some_and(|s| s.contains("/context-pack"))));
    let context = Context::new(f.refs.store.clone());
    let q: ComposeRequest = serde_json::from_value(json!({"subject":{"kind":"free_text","text":"Personal contract","path_hints":["docs/specs/personal.md"]},"repository":f.scope.upstream_project_id,"profile":"custom","max_tokens":16000})).unwrap();
    let pack = context
        .compose(&f.scope, &f.fence, "initial-contract", q.clone())
        .await
        .unwrap();
    assert!(pack
        .sections
        .contracts
        .entries
        .iter()
        .any(|e| e.path == "docs/specs/personal.md" && e.summary.contains("never")));
    git_cmd(
        &path,
        &["mv", "docs/specs/personal.md", "docs/specs/renamed.md"],
    );
    git_cmd(&path, &["rm", "crates/memory-protocol/src/context.rs"]);
    git_cmd(
        &path,
        &[
            "commit",
            "-m",
            "Rename and remove selected synthetic sources",
        ],
    );
    let next = f.queue().await;
    assert_eq!(
        context
            .inspect(&f.scope, &f.fence, &pack.pack_id)
            .await
            .unwrap()["evidence_state"],
        "unavailable"
    );
    f.finish(next).await;
    let rows: Vec<Value> = sqlx::query_scalar(
        "SELECT payload FROM memory_reference_entries WHERE snapshot_id=$1 AND kind='row'",
    )
    .bind(next)
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert!(!rows.iter().any(|r| r["index_kind"] != "history"
        && (r["anchor"]["path"] == "docs/specs/personal.md"
            || r["anchor"]["path"] == "crates/memory-protocol/src/context.rs")));
    assert!(
        rows.iter().any(|r| r["index_kind"] == "history"
            && r["metadata"]["touched_paths"]
                .as_array()
                .is_some_and(|paths| paths.contains(&json!("docs/specs/personal.md")))),
        "immutable typed history preserves the old anchor"
    );
    assert!(rows
        .iter()
        .any(|r| r["anchor"]["path"] == "docs/specs/renamed.md"));
    let pack = context
        .compose(&f.scope, &f.fence, "renamed-contract", q.clone())
        .await
        .unwrap();
    assert!(!pack
        .sections
        .contracts
        .entries
        .iter()
        .any(|e| e.path == "docs/specs/personal.md"));
    f.refs
        .exclusions(&f.scope, &f.fence, 1, vec!["docs/specs".into()], false)
        .await
        .unwrap();
    assert!(context
        .compose(&f.scope, &f.fence, "renamed-contract", q.clone())
        .await
        .is_err());
    assert_eq!(
        context
            .inspect(&f.scope, &f.fence, &pack.pack_id)
            .await
            .unwrap()["evidence_state"],
        "unavailable"
    );
    let export = context.export_page(&f.scope, &f.fence, None).await.unwrap();
    assert!(export["packs"]
        .as_array()
        .unwrap()
        .iter()
        .all(|p| p["copy"].is_null()));
    f.source.revision = 2;
    let job = f.queue().await;
    f.finish(job).await;
    let pack = context
        .compose(&f.scope, &f.fence, "excluded-contract", q)
        .await
        .unwrap();
    assert!(!pack
        .sections
        .contracts
        .entries
        .iter()
        .any(|e| e.path.starts_with("docs/specs/")));
}
