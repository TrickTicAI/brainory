use super::*;
use crate::memory::domain::{Applicability, Source, Version, FIXTURE_SCHEMA, SOURCE_REVISION};
use memory_protocol::memory::ActorKind;
#[path = "store_tests/local.rs"]
mod local;

struct Fixture {
    store: FixtureRecoveryStore,
    item_id: String,
    lineage: Uuid,
    source: Uuid,
    grant: Uuid,
}
async fn fixture() -> Fixture {
    fixture_count(1).await
}
async fn fixture_count(count: usize) -> Fixture {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let user: Uuid = sqlx::query_scalar(
        "INSERT INTO users(display_name) VALUES('synthetic recovery owner') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let scope = Scope {
        tenant_id: Uuid::new_v4(),
        actor_id: Uuid::new_v4(),
        installation_id: Uuid::new_v4(),
        authority_id: Uuid::new_v4(),
        authority_epoch: 1,
        binding_id: Uuid::new_v4(),
        binding_revision: 1,
        repository_id: Some(Uuid::new_v4()),
        scope_type: "project".into(),
        upstream_owner_id: "fixture-owner".into(),
        upstream_project_id: "fixture-project".into(),
        actor_kind: ActorKind::Owner,
        grant_revision: 1,
        capabilities: vec!["memory.erase".into(), "memory.manage_content".into()],
        sensitivities: vec!["normal".into(), "internal".into()],
        read_only: false,
    };
    let grant = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_facade_authorities(id,installation_id,base_url,epoch) VALUES($1,$2,'http://127.0.0.1:1',1)").bind(scope.authority_id).bind(scope.installation_id).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES($1,$2,$3,'fixture-owner')").bind(scope.tenant_id).bind(user).bind(scope.authority_id).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,'project','fixture-project')").bind(scope.binding_id).bind(scope.tenant_id).bind(scope.repository_id).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$1,$4,$5,false,now()+interval '1 hour')").bind(grant).bind(scope.binding_id).bind(scope.actor_id).bind(&scope.capabilities).bind(&scope.sensitivities).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode) VALUES($1,true,ARRAY[1,1,1],1,true,'read_only')").bind(scope.binding_id).execute(&pool).await.unwrap();
    let mut fence = Fence {
        policy_epochs: vec![1, 1, 1],
        permission_revision: 1,
        deletion_watermark: 0,
        mode: Mode::ReadOnly,
        paused: false,
    };
    let items = ItemStore::new(pool.clone(), AuthoritySelection::OwnedFixture);
    let mut record = crate::memory::domain::tests::record();
    record.applicability = Applicability::Project {
        repository_id: scope.repository_id.unwrap(),
    };
    let source = Uuid::new_v4();
    let version = Version {
        record: record.clone(),
        sources: vec![Source {
            id: format!("memsrc_{}", Uuid::new_v4()),
            incarnation_id: source,
            source_type: "run".into(),
            source_id: "synthetic-run".into(),
            trust_tier: "owner".into(),
            source_authority: "owner".into(),
            excerpt_ref: None,
            evidence_note: None,
            metadata: json!({}),
            created_at: record.created_at.clone(),
            extensions: Default::default(),
        }],
        recorded_until: None,
        successor_id: None,
    };
    let mut versions = vec![version.clone()];
    for _ in 1..count {
        let mut extra = version.clone();
        extra.record.id = format!("mem_{}", Uuid::new_v4());
        extra.record.lineage_id = Uuid::new_v4();
        extra.sources[0].id = format!("memsrc_{}", Uuid::new_v4());
        extra.sources[0].incarnation_id = Uuid::new_v4();
        versions.push(extra);
    }
    items
        .import_fixture(
            &scope,
            &fence,
            items::fixture::FixturePage {
                schema: FIXTURE_SCHEMA.into(),
                source_revision: SOURCE_REVISION.into(),
                snapshot_revision: 1,
                deletion_watermark: 0,
                items: versions,
                erased: vec![],
                next_after: None,
            },
        )
        .await
        .unwrap();
    sqlx::query("UPDATE memory_item_store_state SET mode='off',paused=true,restore_ready=false,policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1").bind(scope.binding_id).execute(&pool).await.unwrap();
    fence.mode = Mode::Off;
    fence.paused = true;
    fence.policy_epochs = vec![2, 1, 1];
    let identity = Identity {
        ledger: Uuid::new_v4(),
        installation: scope.installation_id,
        authority: scope.authority_id,
        authority_epoch: scope.authority_epoch,
        tenant: scope.tenant_id,
        binding: scope.binding_id,
    };
    let store = FixtureRecoveryStore::open(pool, scope, identity, Uuid::new_v4())
        .await
        .unwrap();
    assert_eq!(store.context().await.unwrap().fence, fence);
    Fixture {
        store,
        item_id: record.id,
        lineage: record.lineage_id,
        source,
        grant,
    }
}
async fn intent(f: &Fixture, source: bool) -> Intent {
    let context = f.store.context().await.unwrap();
    let selector = if source {
        family::Selector::Source {
            incarnation_id: f.source,
        }
    } else {
        family::Selector::Item {
            id: f.item_id.clone(),
        }
    };
    let preview = f
        .store
        .items
        .preview_erasure(&f.store.scope, &context.fence, selector)
        .await
        .unwrap();
    Intent {
        request_id: Uuid::new_v4(),
        job_id: Uuid::new_v4(),
        actor_id: f.store.scope.actor_id,
        grant_revision: 1,
        binding_revision: 1,
        preview_id: preview.id,
        preview_digest: preview.digest,
        fence: context.fence,
        lineages: vec![f.lineage],
        source_incarnations: if source { vec![f.source] } else { vec![] },
    }
}
fn prepared(f: &Fixture, intent: &Intent) -> Head {
    Entry::next(
        Head::genesis(f.store.identity.clone()),
        Event::Prepared(Box::new(intent.clone())),
    )
    .unwrap()
    .head
}
async fn counts(f: &Fixture) -> (i64, i64, i64, i64) {
    sqlx::query_as("SELECT s.deletion_watermark,(SELECT count(*) FROM memory_item_erasure_fences WHERE binding_id=s.binding_id),(SELECT count(*) FROM memory_recovery_receipts WHERE binding_id=s.binding_id),(SELECT count(*) FROM memory_item_erasure_jobs WHERE binding_id=s.binding_id) FROM memory_item_store_state s WHERE binding_id=$1")
        .bind(f.store.scope.binding_id).fetch_one(&f.store.pool).await.unwrap()
}

#[tokio::test]
async fn real_fence_and_receipt_commit_atomically_and_dedupe_after_fence_advances() {
    let f = fixture().await;
    let intent = intent(&f, true).await;
    let head = prepared(&f, &intent);
    f.store.authorize(&intent).await.unwrap();
    assert_eq!(f.store.receipt(&intent).await.unwrap(), None);
    let receipt = f.store.commit(&intent, &head).await.unwrap();
    let before = counts(&f).await;
    assert_eq!(before, (1, 1, 1, 1));
    assert_eq!(f.store.commit(&intent, &head).await.unwrap(), receipt);
    assert_eq!(f.store.receipt(&intent).await.unwrap(), Some(receipt));
    assert_eq!(counts(&f).await, before);
    let mut wrong = head.clone();
    wrong.digest[0] ^= 1;
    assert_eq!(f.store.commit(&intent, &wrong).await, Err(Error::Integrity));
    let mut changed = intent.clone();
    changed.source_incarnations.clear();
    assert_eq!(f.store.receipt(&changed).await, Err(Error::Integrity));
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(f.grant)
        .execute(&f.store.pool)
        .await
        .unwrap();
    assert!(f.store.receipt(&intent).await.is_err());
}

#[tokio::test]
async fn receipt_failure_rolls_back_fence_job_and_watermark() {
    let f = fixture().await;
    let intent = intent(&f, false).await;
    let head = prepared(&f, &intent);
    // A synthetic conflicting opaque receipt forces the last INSERT to fail,
    // after the real D1 helper has inserted its fence inside the same transaction.
    sqlx::query("INSERT INTO memory_recovery_receipts(binding_id,request_id,job_id,actor_id,grant_revision,binding_revision,intent_digest,prepared_sequence,prepared_digest) VALUES($1,$2,$3,$4,1,1,$5,1,$6)")
        .bind(f.store.scope.binding_id).bind(Uuid::new_v4()).bind(Uuid::new_v4()).bind(f.store.scope.actor_id).bind([0u8;32].as_slice()).bind(head.digest.as_slice()).execute(&f.store.pool).await.unwrap();
    assert!(f.store.commit(&intent, &head).await.is_err());
    assert_eq!(counts(&f).await, (0, 0, 1, 0));
    f.store.authorize(&intent).await.unwrap();
}

#[tokio::test]
async fn concurrent_no_receipt_observers_never_apply_two_local_fences() {
    let f = fixture().await;
    let intent = intent(&f, false).await;
    let head = prepared(&f, &intent);
    assert_eq!(f.store.receipt(&intent).await.unwrap(), None);
    assert_eq!(f.store.receipt(&intent).await.unwrap(), None);
    let (a, b) = tokio::join!(
        f.store.commit(&intent, &head),
        f.store.commit(&intent, &head)
    );
    assert!(a.is_ok() || b.is_ok());
    for result in [a, b] {
        if let Err(error) = result {
            assert_eq!(error, Error::Changed);
        }
    }
    f.store.commit(&intent, &head).await.unwrap();
    assert_eq!(counts(&f).await, (1, 1, 1, 1));
}

#[tokio::test]
async fn admission_recomputes_scope_source_closure_and_live_preview() {
    let f = fixture().await;
    let original = intent(&f, true).await;
    for variation in 0..5 {
        let mut changed = original.clone();
        match variation {
            0 => changed.actor_id = Uuid::new_v4(),
            1 => changed.source_incarnations = vec![Uuid::new_v4()],
            2 => changed.lineages = vec![Uuid::new_v4()],
            3 => changed.fence.permission_revision += 1,
            _ => changed.preview_digest = Uuid::new_v4(),
        }
        assert!(f.store.authorize(&changed).await.is_err());
    }
    sqlx::query("UPDATE memory_item_previews SET expires_at=clock_timestamp()-interval '1 second' WHERE id=$1").bind(original.preview_id).execute(&f.store.pool).await.unwrap();
    assert_eq!(f.store.authorize(&original).await, Err(Error::Denied));
    assert_eq!(counts(&f).await, (0, 0, 0, 0));
}

#[tokio::test]
async fn restore_replays_all_local_families_keeps_barrier_closed_and_replay_is_stable() {
    let f = fixture().await;
    let intent = intent(&f, true).await;
    let head = prepared(&f, &intent);
    // Independently verified committed-log replay does not recreate a preview
    // or claim the original actor's grant as current restore authority.
    sqlx::query("DELETE FROM memory_item_previews WHERE binding_id=$1")
        .bind(f.store.scope.binding_id)
        .execute(&f.store.pool)
        .await
        .unwrap();
    f.store.replay(&intent, &head).await.unwrap();
    let context = f.store.context().await.unwrap();
    assert_eq!(context.fence.deletion_watermark, 1);
    assert!(context.barrier_closed);
    for family in super::super::local_families::FAMILIES {
        let expected = if family == "D8.clients_grants" {
            Disposition::NoSelectedOwnedCopies
        } else {
            Disposition::Verified
        };
        assert_eq!(
            f.store
                .verify_family(family, &context, &head)
                .await
                .unwrap()
                .disposition,
            expected,
            "{family}"
        );
    }
    for family in [
        "D11.recovery_exports",
        "D12.external_references",
        "managed_copies",
    ] {
        assert_eq!(
            f.store
                .verify_family(family, &context, &head)
                .await
                .unwrap()
                .disposition,
            Disposition::Pending
        );
    }
    let before: Value =
        sqlx::query_scalar("SELECT to_jsonb(s) FROM memory_item_store_state s WHERE binding_id=$1")
            .bind(f.store.scope.binding_id)
            .fetch_one(&f.store.pool)
            .await
            .unwrap();
    f.store.replay(&intent, &head).await.unwrap();
    let after: Value =
        sqlx::query_scalar("SELECT to_jsonb(s) FROM memory_item_store_state s WHERE binding_id=$1")
            .bind(f.store.scope.binding_id)
            .fetch_one(&f.store.pool)
            .await
            .unwrap();
    assert_eq!(before, after);
    assert_eq!(counts(&f).await, (1, 1, 1, 0));
    assert!(!after["restore_ready"].as_bool().unwrap());
}

#[tokio::test]
async fn checkpoint_binds_identity_restore_generation_and_exact_closed_context() {
    let f = fixture().await;
    let context = f.store.context().await.unwrap();
    let mut stale = context.clone();
    stale.restore_id = Uuid::new_v4();
    assert_eq!(
        f.store.checkpoint(&stale, &context.applied).await,
        Err(Error::Changed)
    );
    let mut foreign = context.applied.clone();
    foreign.identity.ledger = Uuid::new_v4();
    assert_eq!(
        f.store.checkpoint(&context, &foreign).await,
        Err(Error::Changed)
    );
    f.store
        .checkpoint(&context, &context.applied)
        .await
        .unwrap();
    assert_eq!(f.store.context().await.unwrap(), context);
    assert!(FixtureRecoveryStore::open(
        f.store.pool.clone(),
        f.store.scope.clone(),
        f.store.identity.clone(),
        Uuid::new_v4()
    )
    .await
    .is_err());
    sqlx::query("UPDATE memory_item_store_state SET restore_ready=true WHERE binding_id=$1")
        .bind(f.store.scope.binding_id)
        .execute(&f.store.pool)
        .await
        .unwrap();
    assert_eq!(f.store.context().await, Err(Error::Incomplete));
}

#[tokio::test]
async fn adapter_never_accepts_forged_scope_or_expired_grant() {
    let mut f = fixture().await;
    let intent = intent(&f, false).await;
    f.store.scope.upstream_owner_id = "different-owner".into();
    assert_eq!(f.store.authorize(&intent).await, Err(Error::Changed));
    f.store.scope.upstream_owner_id = "fixture-owner".into();
    sqlx::query("UPDATE memory_facade_grants SET expires_at=clock_timestamp()-interval '1 second' WHERE id=$1").bind(f.grant).execute(&f.store.pool).await.unwrap();
    assert!(f.store.authorize(&intent).await.is_err());
    assert_eq!(counts(&f).await, (0, 0, 0, 0));
}

#[tokio::test]
async fn replay_rejects_missing_confirmed_source_membership_and_wrong_independent_identity() {
    let f = fixture().await;
    let original = intent(&f, true).await;
    let mut partial = original.clone();
    partial.lineages = vec![Uuid::new_v4()];
    assert_eq!(
        f.store.replay(&partial, &prepared(&f, &partial)).await,
        Err(Error::Incomplete)
    );
    let mut wrong = prepared(&f, &original);
    wrong.identity.ledger = Uuid::new_v4();
    assert_eq!(
        f.store.replay(&original, &wrong).await,
        Err(Error::Integrity)
    );
    assert_eq!(counts(&f).await, (0, 0, 0, 0));
}
