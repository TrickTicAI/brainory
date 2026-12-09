use super::*;
use crate::memory::store::items::{AuthoritySelection, Confirmation};
use memory_protocol::memory::{
    jobs::{Purpose, Reference, SourceRef},
    Mode,
};
use sqlx::PgPool;

struct Fixture {
    pool: PgPool,
    _scratch: crate::db::scratch::ScratchDatabase,
    docs: Documents,
    scope: Scope,
    fence: Fence,
}
async fn fixture() -> Fixture {
    let (pool, scratch) = crate::db::scratch::ScratchDatabase::migrated("documents").await;
    let user: Uuid = sqlx::query_scalar(
        "INSERT INTO users(display_name) VALUES('synthetic document owner') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let tenant = Uuid::new_v4();
    let authority = Uuid::new_v4();
    let binding = Uuid::new_v4();
    let actor = Uuid::new_v4();
    let repo = Uuid::new_v4();
    let installation = Uuid::new_v4();
    let scope = Scope {
        tenant_id: tenant,
        actor_id: actor,
        installation_id: installation,
        authority_id: authority,
        authority_epoch: 1,
        binding_id: binding,
        binding_revision: 1,
        repository_id: Some(repo),
        scope_type: "project".into(),
        upstream_owner_id: "fixture-owner".into(),
        upstream_project_id: "fixture-project".into(),
        actor_kind: ActorKind::Owner,
        grant_revision: 1,
        capabilities: vec![
            "remember".into(),
            "memory.export".into(),
            "memory.erase".into(),
        ],
        sensitivities: vec!["normal".into()],
        read_only: false,
    };
    sqlx::query("INSERT INTO memory_facade_authorities(id,installation_id,base_url,epoch) VALUES($1,$2,'http://127.0.0.1:1',1)").bind(authority).bind(installation).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES($1,$2,$3,'fixture-owner')").bind(tenant).bind(user).bind(authority).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,'project','fixture-project')").bind(binding).bind(tenant).bind(repo).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$4,$5,$6,false,now()+interval '1 hour')").bind(Uuid::new_v4()).bind(binding).bind(actor).bind(Uuid::new_v4()).bind(&scope.capabilities).bind(&scope.sensitivities).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode) VALUES($1,true,ARRAY[1,1,1],1,true,'learn')").bind(binding).execute(&pool).await.unwrap();
    Fixture {
        _scratch: scratch,
        docs: Documents::new(ItemStore::new(
            pool.clone(),
            AuthoritySelection::OwnedFixture,
        )),
        pool,
        scope,
        fence: Fence {
            policy_epochs: vec![1, 1, 1],
            permission_revision: 1,
            deletion_watermark: 0,
            mode: Mode::Learn,
            paused: false,
        },
    }
}
fn input() -> Input {
    Input {
        version: 1,
        source_kind: "path".into(),
        source_ref: "/fixture/notes.md".into(),
        media_type: "markdown".into(),
        title: "Notes".into(),
        source_sha256: "a".repeat(64),
        text: "Stable owner source. ".repeat(100).trim().into(),
        chunk_chars: 500,
        review_policy: "owner_required".into(),
    }
}
async fn counts(f: &Fixture) -> (i64, i64) {
    let a: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_document_sources")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    let b: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_document_handoffs")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    (a, b)
}

#[tokio::test]
async fn document_interrupted_reply_dedupe_and_late_secret_are_atomic() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let receipt = f
        .docs
        .ingest(&f.scope, &f.fence, "same", input())
        .await
        .unwrap();
    assert!(receipt.chunk_count > 1);
    assert_eq!(counts(&f).await, (1, receipt.chunk_count as i64));
    // The first reply can be lost after commit. Retry with the same key and
    // complete payload returns the original handoff IDs without another write.
    let repeat = f
        .docs
        .ingest(&f.scope, &f.fence, "same", input())
        .await
        .unwrap();
    assert!(repeat.replayed);
    assert_eq!(repeat.handoff_ids, receipt.handoff_ids);
    let duplicate = f
        .docs
        .ingest(&f.scope, &f.fence, "new-key", input())
        .await
        .unwrap();
    assert!(duplicate.replayed);
    let mut late = input();
    late.source_ref = "/fixture/unsafe.md".into();
    late.text
        .push_str(&format!("\nghp_{}", "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789"));
    assert_eq!(
        f.docs
            .ingest(&f.scope, &f.fence, "unsafe", late)
            .await
            .unwrap_err(),
        Error::Invalid
    );
    let mut oversized = input();
    oversized.text = "x".repeat(500_001);
    assert_eq!(
        f.docs
            .ingest(&f.scope, &f.fence, "oversize", oversized)
            .await
            .unwrap_err(),
        Error::Invalid
    );
    assert_eq!(counts(&f).await, (1, receipt.chunk_count as i64));
}

#[tokio::test]
async fn document_modes_exclusions_and_policy_changes_reject_without_writes() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let mut f = fixture().await;
    for mode in [Mode::ReadOnly, Mode::Off] {
        f.fence.mode = mode.clone();
        let label = if mode == Mode::Off {
            "off"
        } else {
            "read_only"
        };
        sqlx::query("UPDATE memory_item_store_state SET mode=$2,policy_epochs=ARRAY[policy_epochs[1]+1,1,1] WHERE binding_id=$1")
            .bind(f.scope.binding_id).bind(label).execute(&f.pool).await.unwrap();
        f.fence.policy_epochs[0] += 1;
        assert!(f
            .docs
            .admit(
                &f.scope,
                &f.fence,
                Source {
                    source_kind: "path".into(),
                    source_ref: input().source_ref
                }
            )
            .await
            .is_err());
        assert!(f
            .docs
            .ingest(&f.scope, &f.fence, "mode", input())
            .await
            .is_err());
    }
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs=ARRAY[policy_epochs[1]+1,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.mode = Mode::Learn;
    f.fence.policy_epochs[0] += 1;
    sqlx::query("UPDATE memory_item_store_state SET paused=true,policy_epochs=ARRAY[policy_epochs[1]+1,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.paused = true;
    f.fence.policy_epochs[0] += 1;
    assert!(f
        .docs
        .admit(
            &f.scope,
            &f.fence,
            Source {
                source_kind: "path".into(),
                source_ref: input().source_ref
            }
        )
        .await
        .is_err());
    assert!(f
        .docs
        .ingest(&f.scope, &f.fence, "paused", input())
        .await
        .is_err());
    sqlx::query("UPDATE memory_item_store_state SET paused=false,policy_epochs=ARRAY[policy_epochs[1]+1,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.paused = false;
    f.fence.policy_epochs[0] += 1;
    sqlx::query("INSERT INTO memory_document_exclusions(tenant_id,scope_id,source_kind,match_kind,pattern) VALUES($1,$2,'path','prefix','/fixture/')")
        .bind(f.scope.tenant_id).bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    assert_eq!(
        f.docs
            .ingest(&f.scope, &f.fence, "stale", input())
            .await
            .unwrap_err(),
        Error::Conflict
    );
    f.fence.policy_epochs[1] += 1;
    assert_eq!(
        f.docs
            .ingest(&f.scope, &f.fence, "excluded", input())
            .await
            .unwrap_err(),
        Error::Denied
    );
    assert_eq!(counts(&f).await, (0, 0));
}

#[tokio::test]
async fn document_erasure_scrubs_copies_and_fences_retries() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    use crate::memory::jobs::family::Family;
    use crate::memory::ports::Sources;
    let mut f = fixture().await;
    let r = f
        .docs
        .ingest(&f.scope, &f.fence, "first", input())
        .await
        .unwrap();
    let mut changed = input();
    changed.source_sha256 = "b".repeat(64);
    changed.text = "Revised owner source. ".repeat(100).trim().into();
    let revised = f
        .docs
        .ingest(&f.scope, &f.fence, "revised", changed)
        .await
        .unwrap();
    let ids: (Uuid, Uuid) =
        sqlx::query_as("SELECT lineage,incarnation FROM memory_document_sources WHERE id=$1")
            .bind(r.id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let source = SourceRef {
        family: "documents".into(),
        id: r.id.to_string(),
        revision: 1,
        lineage: ids.0,
        incarnation: ids.1,
    };
    let reference = Reference {
        scope: f.scope.clone(),
        fence: f.fence.clone(),
        egress_revision: 0,
        workspace_id: None,
        observation_id: None,
        purpose: Purpose::Learning,
        sources: vec![source.clone()],
    };
    let mut tx = f.pool.begin().await.unwrap();
    family::DocumentSources
        .validate(&mut tx, &reference, &source)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    let preview = f
        .docs
        .preview_erasure(&f.scope, &f.fence, r.id)
        .await
        .unwrap();
    let job = Uuid::new_v4();
    f.docs
        .fence_erasure(
            &f.scope,
            &f.fence,
            r.id,
            Confirmation {
                preview_id: preview.id,
                digest: preview.digest,
            },
            job,
            1,
        )
        .await
        .unwrap();
    f.fence.deletion_watermark = 1;
    assert!(f.docs.verify_absent(&f.scope, &f.fence, job).await.unwrap());
    let erased_versions:i64=sqlx::query_scalar("SELECT count(*) FROM memory_document_sources WHERE id=ANY($1) AND erased AND source_ref IS NULL")
        .bind(vec![r.id,revised.id]).fetch_one(&f.pool).await.unwrap();
    assert_eq!(erased_versions, 2);
    assert!(f
        .docs
        .ingest(&f.scope, &f.fence, "first", input())
        .await
        .is_err());
    assert!(f
        .docs
        .ingest(&f.scope, &f.fence, "second", input())
        .await
        .is_err());
    let mut tx = f.pool.begin().await.unwrap();
    assert!(family::DocumentSources
        .validate(&mut tx, &reference, &source)
        .await
        .is_err());
    tx.rollback().await.unwrap();
    let page = f.docs.export_page(&f.scope, &f.fence, None).await.unwrap();
    assert!(
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["source"]["source_ref"].is_null()
                && item["handoff"]["excerpt"].is_null())
    );
    let events = f
        .docs
        .export_events(&f.scope, &f.fence, None)
        .await
        .unwrap();
    assert!(events["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["kind"] == "request"
            && item["data"]["request_key"]
                .as_str()
                .unwrap()
                .starts_with("erased:")));
}

#[tokio::test]
async fn document_export_pages_every_excerpt_and_request() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    use crate::memory::jobs::family::Family;
    let f = fixture().await;
    let mut large = input();
    large.source_ref = "/fixture/large.md".into();
    large.source_sha256 = "b".repeat(64);
    large.text = "Long document sentence. ".repeat(2700).trim().into();
    let receipt = f
        .docs
        .ingest(&f.scope, &f.fence, "large", large)
        .await
        .unwrap();
    assert!(receipt.chunk_count > 100);
    let first = f.docs.export_page(&f.scope, &f.fence, None).await.unwrap();
    assert_eq!(first["items"].as_array().unwrap().len(), 100);
    let after = first["next_after"].as_str().unwrap().parse().unwrap();
    let second = f
        .docs
        .export_page(&f.scope, &f.fence, Some(after))
        .await
        .unwrap();
    assert_eq!(
        100 + second["items"].as_array().unwrap().len(),
        receipt.chunk_count
    );
    assert!(second["next_after"].is_null());
    assert!(first["items"][0]["handoff"]["excerpt"].is_string());
    let events = f
        .docs
        .export_events(&f.scope, &f.fence, None)
        .await
        .unwrap();
    assert_eq!(events["items"].as_array().unwrap().len(), 100);
    let after = events["next_after"].as_str().unwrap().parse().unwrap();
    let rest = f
        .docs
        .export_events(&f.scope, &f.fence, Some(after))
        .await
        .unwrap();
    assert_eq!(
        100 + rest["items"].as_array().unwrap().len(),
        receipt.chunk_count + 2
    );
}

#[tokio::test]
async fn queued_document_needs_fresh_explicit_intake_after_pause() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    use crate::memory::ports::Sources;
    let mut f = fixture().await;
    let receipt = f
        .docs
        .ingest(&f.scope, &f.fence, "first", input())
        .await
        .unwrap();
    let ids: (Uuid, Uuid) =
        sqlx::query_as("SELECT lineage,incarnation FROM memory_document_sources WHERE id=$1")
            .bind(receipt.id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let source = SourceRef {
        family: "documents".into(),
        id: receipt.id.to_string(),
        revision: 1,
        lineage: ids.0,
        incarnation: ids.1,
    };
    let mut reference = Reference {
        scope: f.scope.clone(),
        fence: f.fence.clone(),
        egress_revision: 0,
        workspace_id: None,
        observation_id: None,
        purpose: Purpose::Learning,
        sources: vec![source.clone()],
    };
    sqlx::query("UPDATE memory_item_store_state SET paused=true,policy_epochs=ARRAY[2,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.paused = true;
    f.fence.policy_epochs[0] = 2;
    reference.fence = f.fence.clone();
    let canceled:i64=sqlx::query_scalar("SELECT count(*) FROM memory_document_handoffs WHERE source_id=$1 AND delivery_state='failed' AND safe_failure='policy_changed' AND excerpt IS NULL")
        .bind(receipt.id).fetch_one(&f.pool).await.unwrap();
    assert_eq!(canceled, receipt.chunk_count as i64);
    let mut tx = f.pool.begin().await.unwrap();
    assert!(family::DocumentSources
        .validate(&mut tx, &reference, &source)
        .await
        .is_err());
    tx.rollback().await.unwrap();
    sqlx::query("UPDATE memory_item_store_state SET paused=false,policy_epochs=ARRAY[3,1,1] WHERE binding_id=$1")
        .bind(f.scope.binding_id).execute(&f.pool).await.unwrap();
    f.fence.paused = false;
    f.fence.policy_epochs[0] = 3;
    reference.fence = f.fence.clone();
    let mut tx = f.pool.begin().await.unwrap();
    assert!(family::DocumentSources
        .validate(&mut tx, &reference, &source)
        .await
        .is_err());
    tx.rollback().await.unwrap();
    assert_eq!(
        f.docs
            .ingest(&f.scope, &f.fence, "first", input())
            .await
            .unwrap_err(),
        Error::Conflict
    );
    let fresh = f
        .docs
        .ingest(&f.scope, &f.fence, "explicit-reimport", input())
        .await
        .unwrap();
    assert_eq!(fresh.handoff_ids, receipt.handoff_ids);
    let restored:i64=sqlx::query_scalar("SELECT count(*) FROM memory_document_handoffs WHERE source_id=$1 AND delivery_state='queued' AND excerpt IS NOT NULL")
        .bind(receipt.id).fetch_one(&f.pool).await.unwrap();
    assert_eq!(restored, receipt.chunk_count as i64);
    let history: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_document_handoff_events WHERE source_id=$1",
    )
    .bind(receipt.id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(history, 3 * receipt.chunk_count as i64);
    let mut tx = f.pool.begin().await.unwrap();
    family::DocumentSources
        .validate(&mut tx, &reference, &source)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
}
