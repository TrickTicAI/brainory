use super::*;
use fixture::FixturePage;
use memory_protocol::memory::{ActorKind, Mode};
mod access;
mod erasure;
mod history;
mod metrix;
mod metrix_candidates;
mod metrix_deletions;
mod metrix_feedback;
mod metrix_graph;
mod metrix_operator;
mod metrix_quality;
mod metrix_references;
mod metrix_standalone;
mod upgrade;
struct Fixture {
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
    let pool = crate::db::test_support::test_pool().await.unwrap();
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
    let store = ItemStore::new(pool, AuthoritySelection::OwnedFixture);
    Fixture {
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
fn edit(r: &Record) -> Edit {
    let mut replacement = r.clone();
    replacement.content = "Owner corrected synthetic fact".into();
    Edit {
        expected_revision: r.revision,
        replacement,
        applicability_confirmation: None,
    }
}
async fn perform(f: &Fixture, key: &str, e: Edit) -> Result<write::EditReceipt> {
    f.store
        .edit(&f.scope, &f.fence, &f.record.id, Uuid::new_v4(), key, e)
        .await
}
