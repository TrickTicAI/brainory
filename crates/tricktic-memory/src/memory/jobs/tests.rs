use super::*;
use crate::memory::domain::*;
use crate::memory::store::items::fixture::FixturePage;
use memory_protocol::memory::{ActorKind, Mode};
use registry::{Descriptor, Failure, Handler, PurposeClass, Step};
use sqlx::{Postgres, Transaction};
struct Fixture {
    pool: PgPool,
    _scratch: crate::db::scratch::ScratchDatabase,
    store: ItemStore,
    worker: Worker,
    scope: Scope,
    fence: Fence,
    record: Record,
    grant: Uuid,
    source: Uuid,
}
struct Success;
#[async_trait::async_trait]
impl Handler for Success {
    async fn execute(&self, _: &Context, _: &Value) -> std::result::Result<Step, Failure> {
        Ok(Step {
            done: true,
            result: Value::Null,
        })
    }
    async fn commit(
        &self,
        _: &mut Transaction<'static, Postgres>,
        _: &Reference,
        _: &Value,
    ) -> Result<()> {
        Ok(())
    }
}
fn worker(pool: PgPool, h: Arc<dyn Handler>) -> Worker {
    let mut r = registry::Registry::default();
    r.register(
        Descriptor {
            kind: "memory.consolidate",
            capability: "remember",
            purpose: PurposeClass::Learning,
        },
        h,
    )
    .unwrap();
    Worker::new(pool, AuthoritySelection::OwnedFixture, r)
}
fn request(f: &Fixture) -> Submission {
    Submission {
        version: VERSION,
        kind: "memory.consolidate".into(),
        idempotency_key: Uuid::new_v4(),
        payload: serde_json::json!({"synthetic":"owned queued payload"}),
        reference: Reference {
            scope: f.scope.clone(),
            fence: f.fence.clone(),
            egress_revision: 0,
            workspace_id: None,
            observation_id: None,
            purpose: Purpose::Learning,
            sources: vec![SourceRef {
                family: "items".into(),
                id: f.record.id.clone(),
                revision: f.record.revision,
                lineage: f.record.lineage_id,
                incarnation: f.source,
            }],
        },
    }
}
async fn fixture() -> Fixture {
    let (pool, scratch) = isolated_pool().await;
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
            "remember".into(),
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
    sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode) VALUES($1,true,ARRAY[1,1,1],1,true,'learn')").bind(binding).execute(&pool).await.unwrap();
    let fence = Fence {
        policy_epochs: vec![1, 1, 1],
        permission_revision: 1,
        deletion_watermark: 0,
        mode: Mode::Learn,
        paused: false,
    };
    let mut record = crate::memory::domain::tests::record();
    record.applicability = Applicability::Project {
        repository_id: repo,
    };
    let store = ItemStore::new(pool.clone(), AuthoritySelection::OwnedFixture);
    let source = Uuid::new_v4();
    let mut version = version(record.clone());
    version.sources[0].incarnation_id = source;
    store
        .import_fixture(
            &scope,
            &fence,
            FixturePage {
                schema: FIXTURE_SCHEMA.into(),
                source_revision: SOURCE_REVISION.into(),
                snapshot_revision: 1,
                deletion_watermark: 0,
                items: vec![version],
                erased: vec![],
                next_after: None,
            },
        )
        .await
        .unwrap();
    let worker = worker(pool.clone(), Arc::new(Success));
    Fixture {
        _scratch: scratch,
        worker,
        source,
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
            metadata: serde_json::json!({}),
            created_at: "2026-01-01T00:00:00Z".into(),
            extensions: Default::default(),
        }],
        recorded_until: None,
        successor_id: None,
    }
}
pub(super) mod commit_timeout;
mod dispatch;
mod fences;
mod hosting;
mod hosting_process;
mod priority;
mod queue;
mod runtime_load;

// All worker tests use their own database because maintenance spans bindings.
// Each is removed with its fixture.
async fn isolated_pool() -> (PgPool, crate::db::scratch::ScratchDatabase) {
    crate::db::scratch::ScratchDatabase::migrated("worker").await
}
