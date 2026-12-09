use super::*;
use crate::memory::domain::Applicability;
#[tokio::test]
async fn parallel_worktrees_and_explicit_experiments_never_guess_from_branch_or_path() {
    let f = fixture().await;
    let a = f.observation();
    let mut b = f.observation();
    b.host_id = a.host_id;
    let source_a = f.source(a.clone()).await;
    let source_b = f.source(b.clone()).await;
    let mut records = vec![];
    for (i, o) in [a.clone(), b.clone()].into_iter().enumerate() {
        let mut r = f.record.clone();
        r.id = format!("mem_context_{i}");
        r.lineage_id = Uuid::new_v4();
        r.title = "Fixture context".into();
        r.summary = format!("Fixture context contradictory worktree {i}");
        r.applicability = Applicability::Workspace { observation: o };
        records.push(r);
    }
    f.import(records).await;
    let mut q = f.request();
    q.source_id = Some(source_a);
    q.observation_id = Some(a.id);
    let p = f
        .context
        .compose(&f.scope, &f.fence, "a", q.clone())
        .await
        .unwrap();
    assert_eq!(p.sections.experiential_gotchas.entries.len(), 1);
    assert_eq!(
        p.sections.experiential_gotchas.entries[0].memory_item_id,
        "mem_context_0"
    );
    q.source_id = Some(source_b);
    q.observation_id = Some(b.id);
    let p = f
        .context
        .compose(&f.scope, &f.fence, "b", q.clone())
        .await
        .unwrap();
    assert_eq!(
        p.sections.experiential_gotchas.entries[0].memory_item_id,
        "mem_context_1"
    );
    q.include_historical_workspaces = true;
    let p = f
        .context
        .compose(&f.scope, &f.fence, "both", q.clone())
        .await
        .unwrap();
    assert_eq!(p.sections.experiential_gotchas.entries.len(), 2);
    q.observation_id = Some(Uuid::new_v4());
    assert_eq!(
        f.context
            .compose(&f.scope, &f.fence, "reuse", q)
            .await
            .unwrap_err(),
        Error::Conflict
    );
    // Merged/detached/renamed branch display metadata changes no applicability.
    let general = f
        .context
        .compose(&f.scope, &f.fence, "general", f.request())
        .await
        .unwrap();
    assert!(general.sections.experiential_gotchas.entries.is_empty());
}
#[tokio::test]
async fn off_wrong_scope_revocation_and_late_delivery_policy_changes_deny() {
    let mut f = fixture().await;
    let o = f.observation();
    let source = f.source(o.clone()).await;
    let mut q = f.request();
    q.source_id = Some(source);
    q.observation_id = Some(o.id);
    let pack = f
        .context
        .compose(&f.scope, &f.fence, "before-policy", q.clone())
        .await
        .unwrap();
    q.repository = "other-project".into();
    assert!(f
        .context
        .compose(&f.scope, &f.fence, "cross", q)
        .await
        .is_err());
    sqlx::query("UPDATE memory_item_store_state SET policy_epochs=ARRAY[2,1,1],mode='off' WHERE binding_id=$1").bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    let d = DeliveryRequest {
        pack_id: pack.pack_id.clone(),
        source_id: source,
        observation_id: o.id,
        surface: "prompt".into(),
        sequence: 0,
    };
    assert_eq!(
        f.context
            .deliver(&f.scope, &f.fence, d.clone())
            .await
            .unwrap_err(),
        Error::Conflict
    );
    f.fence.policy_epochs[0] = 2;
    f.fence.mode = Mode::Off;
    assert_eq!(
        f.context
            .deliver(&f.scope, &f.fence, d.clone())
            .await
            .unwrap_err(),
        Error::Denied
    );
    sqlx::query("UPDATE memory_item_store_state SET policy_epochs=ARRAY[3,1,1],mode='read_only' WHERE binding_id=$1")
        .bind(f.scope.binding_id)
        .execute(&f.pool)
        .await
        .unwrap();
    f.fence.policy_epochs[0] = 3;
    f.fence.mode = Mode::ReadOnly;
    assert_eq!(
        f.context
            .inspect(&f.scope, &f.fence, &pack.pack_id)
            .await
            .unwrap()["evidence_state"],
        "unavailable"
    );
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=now() WHERE id=$1")
        .bind(f.grant)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(f
        .context
        .compose(&f.scope, &f.fence, "revoked", f.request())
        .await
        .is_err());
}
#[tokio::test]
async fn current_board_budget_and_stale_commit_evidence_are_preserved() {
    let f = fixture().await;
    let reference = f.references().await;
    let o = f.observation();
    let source = f.source(o.clone()).await;
    let mut q = f.request();
    q.subject = TaskContextSubject::BoardUnit {
        unit_id: "RS-CONTEXT".into(),
        path_hints: vec!["crates/fixture".into()],
    };
    q.source_id = Some(source);
    q.observation_id = Some(o.id);
    let p = f
        .context
        .compose(&f.scope, &f.fence, "board", q.clone())
        .await
        .unwrap();
    assert_eq!(
        p.reference_snapshot.freshness_state,
        // The minimal published fixture has no API route input. Fresh commits
        // retain that partial coverage instead of inventing a complete index.
        ReferenceFreshnessState::Partial
    );
    assert!(!p.sections.work_scope.entries.is_empty());
    assert!(!p.sections.code_anchors.entries.is_empty());
    q.max_tokens = 1;
    assert_eq!(
        f.context
            .compose(&f.scope, &f.fence, "tiny-scope", q.clone())
            .await
            .unwrap_err(),
        Error::Invalid
    );
    sqlx::query("UPDATE memory_reference_sources SET observed=jsonb_build_object('main',$2::text,'board',$2::text) WHERE id=$1").bind(reference.id.parse::<Uuid>().unwrap()).bind("b".repeat(40)).execute(&f.pool).await.unwrap();
    let detail = f
        .context
        .inspect(&f.scope, &f.fence, &p.pack_id)
        .await
        .unwrap();
    assert_eq!(detail["evidence_state"], "unavailable");
    q.max_tokens = 4000;
    let p = f
        .context
        .compose(&f.scope, &f.fence, "stale", q)
        .await
        .unwrap();
    assert_eq!(
        p.reference_snapshot.freshness_state,
        ReferenceFreshnessState::Stale
    );
    assert!(p.warnings.iter().any(|w| w.contains("stale")));
}

#[tokio::test]
async fn foreign_source_and_narrowed_sensitivity_cannot_hydrate_context() {
    let f = fixture().await;
    let foreign = fixture().await;
    let observation = foreign.observation();
    let source = foreign.source(observation.clone()).await;
    let mut q = f.request();
    q.source_id = Some(source);
    q.observation_id = Some(observation.id);
    assert_eq!(
        f.context
            .compose(&f.scope, &f.fence, "foreign-source", q)
            .await
            .unwrap_err(),
        Error::NotFound
    );
    f.references().await;
    let mut q = f.request();
    q.allowed_sensitivities = vec!["normal".into()];
    let pack = f
        .context
        .compose(&f.scope, &f.fence, "narrowed", q)
        .await
        .unwrap();
    assert!(pack.sections.code_anchors.entries.is_empty());
    assert_eq!(
        pack.reference_snapshot.freshness_state,
        ReferenceFreshnessState::Unavailable
    );
}

#[tokio::test]
async fn unobserved_reference_age_labels_pack_and_replay_without_refusal() {
    let f = fixture().await;
    f.references().await;
    sqlx::query("UPDATE memory_reference_sources SET observed_at=clock_timestamp()-interval '3 minutes' WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    let pack = f
        .context
        .compose(&f.scope, &f.fence, "aged", f.request())
        .await
        .unwrap();
    assert_eq!(
        pack.reference_snapshot.freshness_state,
        ReferenceFreshnessState::Stale
    );
    let replay = f
        .context
        .compose(&f.scope, &f.fence, "aged", f.request())
        .await
        .unwrap();
    assert_eq!(pack.pack_id, replay.pack_id);
    assert_eq!(
        f.context
            .inspect(&f.scope, &f.fence, &pack.pack_id)
            .await
            .unwrap()["evidence_state"],
        "available"
    );
    // Snapshot churn causes a new pack under the same request, not stale reuse.
    sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    let fresh = f
        .context
        .compose(&f.scope, &f.fence, "aged", f.request())
        .await
        .unwrap();
    assert_ne!(pack.pack_id, fresh.pack_id);
    assert_eq!(
        fresh.reference_snapshot.freshness_state,
        ReferenceFreshnessState::Stale
    );
}
