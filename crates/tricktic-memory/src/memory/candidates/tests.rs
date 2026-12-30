use super::*;
use crate::memory::store::items::{fixture::FixturePage, AuthoritySelection};
use memory_protocol::memory::{ActorKind, Mode};
struct Fixture {
    pool: crate::db::PgPool,
    store: ItemStore,
    scope: Scope,
    fence: Fence,
    record: Record,
    grant: Uuid,
}
async fn fixture() -> Fixture {
    let f = empty_fixture().await;
    import(&f, vec![version(f.record.clone())]).await.unwrap();
    f
}
async fn empty_fixture() -> Fixture {
    empty_fixture_on(crate::db::test_support::test_pool().await.unwrap()).await
}
async fn empty_fixture_on(pool: crate::db::PgPool) -> Fixture {
    let user: Uuid = sqlx::query_scalar(
        "INSERT INTO users(display_name) VALUES('synthetic item store') RETURNING id",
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
    let grant = Uuid::new_v4();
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
            "memory.inspect".into(),
            "memory.manage_content".into(),
            "memory.export".into(),
            "memory.erase".into(),
        ],
        sensitivities: vec!["normal".into(), "internal".into()],
        read_only: false,
    };
    sqlx::query("INSERT INTO memory_facade_authorities(id,installation_id,base_url,epoch) VALUES($1,$2,'http://127.0.0.1:1',1)").bind(authority).bind(installation).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES($1,$2,$3,'fixture-owner')").bind(tenant).bind(user).bind(authority).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,'project','fixture-project')").bind(binding).bind(tenant).bind(repo).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$4,$5,$6,false,now()+interval '1 hour')").bind(grant).bind(binding).bind(actor).bind(Uuid::new_v4()).bind(&scope.capabilities).bind(&scope.sensitivities).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode) VALUES($1,true,ARRAY[1,1,1],1,true,'read_only')").bind(binding).execute(&pool).await.unwrap();
    let fence = Fence {
        policy_epochs: vec![1, 1, 1],
        permission_revision: 1,
        deletion_watermark: 0,
        mode: Mode::ReadOnly,
        paused: false,
    };
    let mut record = crate::memory::domain::tests::record();
    record.applicability = Applicability::Project {
        repository_id: repo,
    };
    let store = ItemStore::new(pool.clone(), AuthoritySelection::OwnedFixture);
    Fixture {
        pool,
        store,
        scope,
        fence,
        record,
        grant,
    }
}
fn version(record: Record) -> Version {
    Version {
        record,
        sources: vec![Source {
            id: "source-1".into(),
            incarnation_id: Uuid::new_v4(),
            source_type: "run".into(),
            source_id: "external-run-1".into(),
            trust_tier: "owner".into(),
            source_authority: "owner".into(),
            excerpt_ref: Some("Synthetic source excerpt".into()),
            evidence_note: Some("Synthetic evidence".into()),
            metadata: serde_json::json!({"revoked":true}),
            created_at: "2026-01-01T00:00:00Z".into(),
            extensions: Default::default(),
        }],
        recorded_until: None,
        successor_id: None,
    }
}
async fn import(f: &Fixture, items: Vec<Version>) -> Result<()> {
    f.store
        .import_fixture(
            &f.scope,
            &f.fence,
            FixturePage {
                schema: FIXTURE_SCHEMA.into(),
                source_revision: SOURCE_REVISION.into(),
                snapshot_revision: 1,
                deletion_watermark: f.fence.deletion_watermark,
                items,
                erased: vec![],
                next_after: None,
            },
        )
        .await
}

fn proposal(f: &Fixture) -> Proposal {
    Proposal {
        record: f.record.clone(),
        sources: version(f.record.clone()).sources,
        target: None,
        admission_id: None,
        forget: false,
    }
}
async fn create(f: &Fixture, key: &str, p: Proposal) -> String {
    f.store
        .create_candidate(&f.scope, &f.fence, key, p)
        .await
        .unwrap()["candidate"]["id"]
        .as_str()
        .unwrap()
        .into()
}
fn review(action: &str) -> Review {
    Review {
        expected_revision: 1,
        action: action.into(),
        merge_target: None,
        applicability: None,
        applicability_confirmation: None,
    }
}
mod approvals;
mod gates;
mod reviews;

mod agents;

mod dispatch;
mod duplicates;

mod write_rejections;

/// EX-164: a save without a title is titled by its own first sentence.
#[test]
fn untitled_saves_get_a_specific_title_from_their_content() {
    use super::tools::{title_from, UNTITLED};
    assert_eq!(
        title_from("## Nightly export keeps gzip archives. the owner accepted this on review."),
        "Nightly export keeps gzip archives"
    );
    assert_eq!(
        title_from("\n- Use port 5433 for the scratch database\nMore detail."),
        "Use port 5433 for the scratch database"
    );
    let long = title_from(&"word ".repeat(80));
    assert!(long.chars().count() <= 120 && long.ends_with('…') && !long.contains("  "));
    assert_eq!(title_from("  \n"), UNTITLED);
}
