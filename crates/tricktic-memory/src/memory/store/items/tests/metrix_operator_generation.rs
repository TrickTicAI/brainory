//! Nested under metrix_operator: reuses its real private nonfixture importer.
use super::*;
use crate::memory::control_plane::cutover_generation as generation;

fn generation_root(s: &Setup) -> roster::Root {
    let path = s.directory.join("independent-generation");
    fs::create_dir(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    // SAFETY: geteuid has no preconditions.
    roster::Root::open(&path, unsafe { libc::geteuid() }, Uuid::new_v4()).unwrap()
}
fn input<'a>(
    s: &'a Setup,
    store: &'a ItemStore,
    root: &'a roster::Root,
    head: &'a roster::Head,
    raw: &'a [String],
) -> generation::ClosedInput<'a> {
    generation::ClosedInput {
        store,
        scope: &s.f.scope,
        fence: &s.f.fence,
        raw_groups: raw,
        roster_root: root,
        identity: &s.manifest.identity,
        roster_head: head,
    }
}
async fn counts(s: &Setup) -> (i64, bool) {
    sqlx::query_as("SELECT (SELECT count(*) FROM memory_cutover_generations WHERE binding_id=$1),restore_ready FROM memory_item_store_state WHERE binding_id=$1")
  .bind(s.f.scope.binding_id).fetch_one(&s.f.store.pool).await.unwrap()
}
#[tokio::test]
async fn generation_lost_response_and_interrupted_artifact_retry_exactly_without_opening() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    for fault in [
        generation::Fault::AfterArtifact,
        generation::Fault::AfterSqlCommit,
    ] {
        let s = Setup::new().await;
        let store = s.store();
        s.complete(&store).await;
        let root = generation_root(&s);
        let roster = s.root();
        let head = s.manifest.head().unwrap();
        let raw = [s.raw.clone()];
        let inputs = [input(&s, &store, &roster, &head, &raw)];
        let publication = Uuid::new_v4();
        let restore = Uuid::new_v4();
        assert!(generation::publish_fault(
            &root,
            &store.pool,
            None,
            publication,
            restore,
            &inputs,
            fault
        )
        .await
        .is_err());
        assert_eq!(
            counts(&s).await,
            (
                if fault == generation::Fault::AfterSqlCommit {
                    1
                } else {
                    0
                },
                false
            )
        );
        let pinned = generation::publish(&root, &store.pool, None, publication, restore, &inputs)
            .await
            .unwrap();
        assert_eq!(
            generation::publish(&root, &store.pool, None, publication, restore, &inputs)
                .await
                .unwrap(),
            pinned
        );
        assert_eq!(counts(&s).await, (1, false));
        assert!(generation::publish(
            &root,
            &store.pool,
            None,
            Uuid::new_v4(),
            Uuid::new_v4(),
            &inputs
        )
        .await
        .is_err());
        // Changing input/generation on a lost-response retry is never an exact replay.
        assert!(generation::publish(
            &root,
            &store.pool,
            None,
            publication,
            Uuid::new_v4(),
            &inputs
        )
        .await
        .is_err());
        let pin = generation::Pin::acquire(&root, &pinned).unwrap();
        let mut tx = store.pool.begin().await.unwrap();
        pin.verify_closed(&mut tx).await.unwrap();
        tx.rollback().await.unwrap();
        assert!(generation::activation_unavailable(pin.manifest()).is_err());
        drop(pin);
        // Neither an existing history row nor its projection can be rewound in SQL.
        assert!(sqlx::query(
            "UPDATE memory_cutover_generations SET restore_generation=$2 WHERE binding_id=$1"
        )
        .bind(s.f.scope.binding_id)
        .bind(Uuid::new_v4())
        .execute(&store.pool)
        .await
        .is_err());
        assert!(
            sqlx::query("DELETE FROM memory_cutover_generations WHERE binding_id=$1")
                .bind(s.f.scope.binding_id)
                .execute(&store.pool)
                .await
                .is_err()
        );
        assert!(sqlx::query(
            "UPDATE memory_cutover_current_generation SET revision=0 WHERE binding_id=$1"
        )
        .bind(s.f.scope.binding_id)
        .execute(&store.pool)
        .await
        .is_err());
        assert_eq!(counts(&s).await, (1, false));
    }
}
#[tokio::test]
async fn generation_reverifies_native_history_and_rolls_back_changed_phase_or_authority() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    for fault in [
        generation::Fault::SourceAfterObservation,
        generation::Fault::SourceInTransaction,
        generation::Fault::PhaseInTransaction,
        generation::Fault::GrantExpiredBeforeCommit,
    ] {
        let s = Setup::new().await;
        let store = s.store();
        s.complete(&store).await;
        let root = generation_root(&s);
        let roster = s.root();
        let head = s.manifest.head().unwrap();
        let raw = [s.raw.clone()];
        let inputs = [input(&s, &store, &roster, &head, &raw)];
        assert!(generation::publish_fault(
            &root,
            &store.pool,
            None,
            Uuid::new_v4(),
            Uuid::new_v4(),
            &inputs,
            fault
        )
        .await
        .is_err());
        assert_eq!(counts(&s).await, (0, false));
        let grant_live: bool = sqlx::query_scalar("SELECT expires_at>clock_timestamp() AND revoked_at IS NULL FROM memory_facade_grants WHERE id=$1")
            .bind(s.f.grant).fetch_one(&store.pool).await.unwrap();
        assert!(grant_live); // failed transaction must roll back authority changes

        assert!(!s
            .directory
            .join("independent-generation/generation-head.json")
            .exists());
        let unchanged:bool=sqlx::query_scalar("SELECT bool_and(recorded_until IS NULL AND is_latest) FROM memory_item_versions WHERE binding_id=$1")
   .bind(s.f.scope.binding_id).fetch_one(&store.pool).await.unwrap();
        assert_eq!(
            unchanged,
            fault != generation::Fault::SourceAfterObservation
        );
    }
}
#[tokio::test]
async fn generation_rejects_cross_binding_pool_stale_fence_changed_raw_and_stale_roster() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let s = Setup::new().await;
    let store = s.store();
    s.complete(&store).await;
    let root = generation_root(&s);
    let roster = s.root();
    let head = s.manifest.head().unwrap();
    let raw = [s.raw.clone()];
    let inputs = [input(&s, &store, &roster, &head, &raw)];
    let wrong_pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy_with(store.pool.connect_options().as_ref().clone());
    assert!(generation::publish(
        &root,
        &wrong_pool,
        None,
        Uuid::new_v4(),
        Uuid::new_v4(),
        &inputs
    )
    .await
    .is_err());
    let mut scope = s.f.scope.clone();
    scope.binding_id = Uuid::new_v4();
    let bad = [generation::ClosedInput {
        scope: &scope,
        ..input(&s, &store, &roster, &head, &raw)
    }];
    assert!(generation::publish(
        &root,
        &store.pool,
        None,
        Uuid::new_v4(),
        Uuid::new_v4(),
        &bad
    )
    .await
    .is_err());
    let mut fence = s.f.fence.clone();
    fence.permission_revision += 1;
    let bad = [generation::ClosedInput {
        fence: &fence,
        ..input(&s, &store, &roster, &head, &raw)
    }];
    assert!(generation::publish(
        &root,
        &store.pool,
        None,
        Uuid::new_v4(),
        Uuid::new_v4(),
        &bad
    )
    .await
    .is_err());
    let raw_changed = [format!("{} ", s.raw)];
    let bad = [input(&s, &store, &roster, &head, &raw_changed)];
    assert!(generation::publish(
        &root,
        &store.pool,
        None,
        Uuid::new_v4(),
        Uuid::new_v4(),
        &bad
    )
    .await
    .is_err());
    let mut next = s.manifest.clone();
    next.previous = Some(head.clone());
    next.revision += 1;
    next.publication_id = Uuid::new_v4();
    roster::Roster::new(store.pool.clone(), s.root())
        .publish(&next)
        .await
        .unwrap();
    assert!(generation::publish(
        &root,
        &store.pool,
        None,
        Uuid::new_v4(),
        Uuid::new_v4(),
        &inputs
    )
    .await
    .is_err());
    assert_eq!(counts(&s).await, (0, false));
}
#[tokio::test]
async fn independent_head_does_not_adopt_sql_only_future_generation() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let s = Setup::new().await;
    let store = s.store();
    s.complete(&store).await;
    let root = generation_root(&s);
    let roster = s.root();
    let head = s.manifest.head().unwrap();
    let raw = [s.raw.clone()];
    let inputs = [input(&s, &store, &roster, &head, &raw)];
    let publication = Uuid::new_v4();
    let restore = Uuid::new_v4();
    let current = generation::publish(&root, &store.pool, None, publication, restore, &inputs)
        .await
        .unwrap();
    // The independently pinned generation also binds the exact inactive Fence.
    // A caller-owned SQL change inside this very transaction must be rejected.
    let pin = generation::Pin::acquire(&root, &current).unwrap();
    let mut tx = store.pool.begin().await.unwrap();
    sqlx::query("UPDATE memory_item_store_state SET permission_revision=permission_revision+1 WHERE binding_id=$1")
        .bind(s.f.scope.binding_id).execute(&mut *tx).await.unwrap();
    assert!(pin.verify_closed(&mut tx).await.is_err());
    tx.rollback().await.unwrap();
    drop(pin);
    // Simulate a divergent owner-written SQL projection using valid forward-only
    // SQL. No disabled triggers, fake GUC or mutation of immutable history.
    sqlx::query("INSERT INTO memory_cutover_generations(binding_id,root_id,revision,restore_generation,publication_id,manifest_sha256,import_pin) SELECT binding_id,root_id,revision+1,$2,$3,$4,import_pin FROM memory_cutover_generations WHERE binding_id=$1")
  .bind(s.f.scope.binding_id).bind(Uuid::new_v4()).bind(Uuid::new_v4()).bind("f".repeat(64)).execute(&store.pool).await.unwrap();
    sqlx::query(
        "UPDATE memory_cutover_current_generation SET revision=revision+1 WHERE binding_id=$1",
    )
    .bind(s.f.scope.binding_id)
    .execute(&store.pool)
    .await
    .unwrap();
    let pin = generation::Pin::acquire(&root, &current).unwrap();
    let mut tx = store.pool.begin().await.unwrap();
    assert!(pin.verify_closed(&mut tx).await.is_err());
    tx.rollback().await.unwrap();
    drop(pin);
    // Exact retry does not erase the contradictory current projection.
    assert!(
        generation::publish(&root, &store.pool, None, publication, restore, &inputs)
            .await
            .is_err()
    );
    assert_eq!(counts(&s).await, (2, false));
}

#[tokio::test]
async fn generation_head_changed_during_sealing_is_never_overwritten_as_success() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    for fault in [
        generation::Fault::HeadBeforeCommit,
        generation::Fault::HeadAfterSqlCommit,
    ] {
        let s = Setup::new().await;
        let store = s.store();
        s.complete(&store).await;
        let root = generation_root(&s);
        let roster = s.root();
        let head = s.manifest.head().unwrap();
        let raw = [s.raw.clone()];
        let inputs = [input(&s, &store, &roster, &head, &raw)];
        let publication = Uuid::new_v4();
        let restore = Uuid::new_v4();
        assert!(generation::publish_fault(
            &root,
            &store.pool,
            None,
            publication,
            restore,
            &inputs,
            fault
        )
        .await
        .is_err());
        assert_eq!(
            counts(&s).await,
            (
                if fault == generation::Fault::HeadAfterSqlCommit {
                    1
                } else {
                    0
                },
                false
            )
        );
        let actual: generation::Head = serde_json::from_slice(
            &fs::read(
                s.directory
                    .join("independent-generation/generation-head.json"),
            )
            .unwrap(),
        )
        .unwrap();
        assert_ne!(actual.publication_id, publication);
        assert!(generation::Pin::acquire(&root, &actual).is_err());
        // The operator must resolve contradictory custody explicitly. An exact
        // retry may not replace an independently changed head just to progress.
        assert!(
            generation::publish(&root, &store.pool, None, publication, restore, &inputs)
                .await
                .is_err()
        );
    }
}
