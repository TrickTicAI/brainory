use super::*;
use crate::memory::recovery::local_families::{LocalFamilies, State, FAMILIES};

#[test]
fn registry_covers_exact_local_family_set_with_bounded_static_diagnostics() {
    let mut actual = FAMILIES.to_vec();
    actual.sort_unstable();
    actual.dedup();
    let mut expected: Vec<_> = REQUIRED_FAMILIES
        .iter()
        .copied()
        .filter(|name| {
            !matches!(
                *name,
                "D11.recovery_exports" | "D12.external_references" | "managed_copies"
            )
        })
        .collect();
    expected.sort_unstable();
    assert_eq!(actual, expected);
    for family in FAMILIES {
        let error = crate::memory::recovery::local_families::Failure {
            family,
            cause: crate::memory::jobs::Error::Denied,
        };
        assert!(error.stage().starts_with("family_"));
        assert!(error.stage().len() <= 64);
    }
}

#[tokio::test]
async fn dirty_existing_candidate_review_stays_pending_without_fence_reinsert() {
    let f = fixture().await;
    let intent = intent(&f, false).await;
    let head = prepared(&f, &intent);
    let candidate = format!("cand_{}", Uuid::new_v4());
    sqlx::query("INSERT INTO memory_write_candidates(id,tenant_id,binding_id,actor_id,credential_id,sensitivity,lineages,source_incarnations,payload) VALUES($1,$2,$3,$4,$5,'internal',ARRAY[$6::uuid],'{}','{}')")
        .bind(&candidate).bind(f.store.scope.tenant_id).bind(f.store.scope.binding_id).bind(f.store.scope.actor_id).bind(f.grant).bind(f.lineage).execute(&f.store.pool).await.unwrap();
    f.store.commit(&intent, &head).await.unwrap();
    // Reconstruct a dirty copied review after its immutable fence was restored.
    // No trigger or guard is disabled; D2 has no repair hook for this state.
    sqlx::query("INSERT INTO memory_write_reviews(id,candidate_id,actor_id,action,payload) VALUES($1,$2,$3,'review','{}')")
        .bind(Uuid::new_v4()).bind(candidate).bind(f.store.scope.actor_id).execute(&f.store.pool).await.unwrap();
    let context = f.store.context().await.unwrap();
    assert_eq!(
        f.store
            .verify_family("D2.candidates_reviews_approvals", &context, &head)
            .await
            .unwrap()
            .disposition,
        Disposition::Pending
    );
    assert_eq!(f.store.replay(&intent, &head).await, Err(Error::Incomplete));
    assert_eq!(counts(&f).await, (1, 1, 1, 1));
    let remaining:i64=sqlx::query_scalar("SELECT count(*) FROM memory_write_reviews r JOIN memory_write_candidates c ON c.id=r.candidate_id WHERE c.binding_id=$1 AND r.payload IS NOT NULL")
        .bind(f.store.scope.binding_id).fetch_one(&f.store.pool).await.unwrap();
    assert_eq!(remaining, 1);
}

#[tokio::test]
async fn selected_client_requires_real_cleanup_ack_and_no_selection_is_derived() {
    let f = fixture().await;
    let intent = intent(&f, false).await;
    let head = prepared(&f, &intent);
    f.store.commit(&intent, &head).await.unwrap();
    let context = f.store.context().await.unwrap();
    let local = LocalFamilies::fixture(f.store.pool.clone());
    assert_eq!(
        local
            .verify(
                &f.store.scope,
                &context.fence,
                intent.job_id,
                "D8.clients_grants"
            )
            .await
            .unwrap()
            .state,
        State::NoSelectedClients
    );
    sqlx::query("INSERT INTO memory_clients(id,binding_id,host_id,daemon_id,owner_actor,home,origin,erased,revoked,cleanup_complete) VALUES($1,$2,$3,$4,$5,'{}','https://memory.example.invalid',true,true,false)")
        .bind(f.lineage).bind(f.store.scope.binding_id).bind(Uuid::new_v4()).bind(Uuid::new_v4()).bind(f.store.scope.actor_id).execute(&f.store.pool).await.unwrap();
    assert_eq!(
        local
            .verify(
                &f.store.scope,
                &context.fence,
                intent.job_id,
                "D8.clients_grants"
            )
            .await
            .unwrap()
            .state,
        State::Pending
    );
    assert_eq!(
        f.store
            .verify_family("D8.clients_grants", &context, &head)
            .await
            .unwrap()
            .disposition,
        Disposition::Pending
    );
    assert_eq!(
        f.store
            .verify_family("managed_copies", &context, &head)
            .await
            .unwrap()
            .disposition,
        Disposition::Pending
    );
}

#[tokio::test]
async fn two_jobs_use_current_fence_and_stale_context_or_revoked_grant_rejects() {
    let mut f = fixture_count(2).await;
    let first = intent(&f, false).await;
    let first_head = prepared(&f, &first);
    f.store.commit(&first, &first_head).await.unwrap();
    let stale = f.store.context().await.unwrap();
    let second: (String, Uuid) = sqlx::query_as(
        "SELECT id,lineage_id FROM memory_item_versions WHERE binding_id=$1 AND id<>$2",
    )
    .bind(f.store.scope.binding_id)
    .bind(&f.item_id)
    .fetch_one(&f.store.pool)
    .await
    .unwrap();
    f.item_id = second.0;
    f.lineage = second.1;
    let second = intent(&f, false).await;
    let committed = Entry::next(
        first_head.clone(),
        Event::Committed {
            request_id: first.request_id,
            intent_digest: first.digest(),
        },
    )
    .unwrap()
    .head;
    let second_head = Entry::next(committed, Event::Prepared(Box::new(second.clone())))
        .unwrap()
        .head;
    f.store.commit(&second, &second_head).await.unwrap();
    f.store.replay(&first, &first_head).await.unwrap();
    f.store.replay(&second, &second_head).await.unwrap();
    let current = f.store.context().await.unwrap();
    assert_eq!(current.fence.deletion_watermark, 3);
    let local = LocalFamilies::fixture(f.store.pool.clone());
    let all = local
        .reconcile_job(&f.store.scope, &current.fence, first.job_id)
        .await
        .unwrap();
    assert_eq!(all.len(), 17);
    assert_eq!(
        f.store
            .verify_family("D1.items_versions_sources", &stale, &second_head)
            .await,
        Err(Error::Changed)
    );
    assert_eq!(
        f.store
            .verify_family("D1.items_versions_sources", &current, &second_head)
            .await
            .unwrap()
            .disposition,
        Disposition::Verified
    );
    let before = counts(&f).await;
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(f.grant)
        .execute(&f.store.pool)
        .await
        .unwrap();
    assert!(local
        .verify(
            &f.store.scope,
            &current.fence,
            first.job_id,
            "D1.items_versions_sources"
        )
        .await
        .is_err());
    assert_eq!(counts(&f).await, before);
}
