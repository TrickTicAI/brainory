use super::*;
use crate::memory::store::items::{fixture::FixturePage, AuthoritySelection};
use memory_protocol::memory::{ActorKind, Mode};
use memory_protocol::Uuid;
pub(crate) struct Fixture {
    pub(crate) pool: crate::db::PgPool,
    pub(crate) store: ItemStore,
    pub(crate) retrieval: Retrieval,
    pub(crate) scope: Scope,
    pub(crate) fence: Fence,
    pub(crate) record: Record,
    pub(crate) grant: Uuid,
}
async fn fixture() -> Fixture {
    let f = empty_fixture().await;
    import(&f, vec![version(f.record.clone())]).await.unwrap();
    f
}
async fn empty_fixture() -> Fixture {
    empty_fixture_with_pool(crate::db::test_support::test_pool().await.unwrap()).await
}
pub(crate) async fn empty_fixture_with_pool(pool: crate::db::PgPool) -> Fixture {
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
            "recall".into(),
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
        retrieval: Retrieval {
            store: store.clone(),
            provider: None,
        },
        pool,
        store,
        scope,
        fence,
        record,
        grant,
    }
}
pub(crate) fn version(record: Record) -> Version {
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
            metadata: serde_json::json!({}),
            created_at: "2026-01-01T00:00:00Z".into(),
            extensions: Default::default(),
        }],
        recorded_until: None,
        successor_id: None,
    }
}
pub(crate) async fn import(f: &Fixture, items: Vec<Version>) -> Result<()> {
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

mod automatic_latency;
mod bounded_reliability;
mod bounded_sql;
mod concurrent_latency;
mod current_version;
pub(crate) mod events;
mod latency;
mod lifecycle;
mod lock_order;
mod lookup_overhead;
mod maintenance;
mod project_rulebook;
mod races;
mod roundtrip;
mod transitions;
pub(crate) fn query() -> Recall {
    Recall {
        query_source: Some("task_start".into()),
        query: "synthetic".into(),
        budget: Budget {
            max_items: Some(20),
            max_tokens: Some(8000),
            ..Default::default()
        },
        include_content: true,
        ..Default::default()
    }
}
fn request(f: &Fixture, path: &str, body: Value) -> memory_protocol::memory::Dispatch {
    memory_protocol::memory::Dispatch {
        contract_version: memory_protocol::memory::ADAPTER_VERSION.into(),
        request_id: Uuid::new_v4(),
        scope: f.scope.clone(),
        fence: f.fence.clone(),
        method: "POST".into(),
        path: path.into(),
        query: None,
        body,
        idempotency_key: None,
        expected_revision: None,
        stream_cursor: None,
    }
}

mod http;

mod workspaces;

mod identifiers;

mod feedback;

mod operational;

mod quality;

mod causal_ab;
mod session_link;

mod benchmark;

mod automatic;

mod coding;
mod component;
mod query_plan;
mod search_documents;
mod stage_diagnostics;

mod collection;
mod deliberate_evidence;

mod carried;
mod jev;
mod lite_ranking;
mod mem128_actual;
mod mem133;
mod omitted;
mod owner_rules;
mod saved_at;
mod standing;
mod standing_default;
pub(crate) mod statements;
