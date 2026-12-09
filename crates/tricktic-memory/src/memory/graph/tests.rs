use super::*;
use crate::memory::{
    domain::{Applicability, Source, Version},
    ports::{Model, Permit},
    store::items::{fixture::FixturePage, AuthoritySelection},
};
use memory_protocol::memory::{
    jobs::{Purpose, Submission},
    ActorKind, Mode,
};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
mod adversarial;
mod connections;
mod curation;
mod dispatch;
mod experiment;
mod lifecycle;
mod traversal;
mod worker;
struct Fixture {
    pool: PgPool,
    _scratch: crate::db::scratch::ScratchDatabase,
    graph: Graph,
    scope: Scope,
    fence: Fence,
    reference: Reference,
    record: Record,
}
async fn fixture() -> Fixture {
    let (pool, scratch) = crate::db::scratch::ScratchDatabase::migrated("graph").await;
    let user: Uuid = sqlx::query_scalar(
        "INSERT INTO users(display_name) VALUES('synthetic graph owner') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let tenant = Uuid::new_v4();
    let authority = Uuid::new_v4();
    let installation = Uuid::new_v4();
    let binding = Uuid::new_v4();
    let actor = Uuid::new_v4();
    let repo = Uuid::new_v4();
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
        capabilities: [
            "remember",
            "recall",
            "memory.inspect",
            "memory.manage_content",
            "memory.export",
            "memory.erase",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
        sensitivities: vec!["normal".into(), "internal".into()],
        read_only: false,
    };
    sqlx::query("INSERT INTO memory_facade_authorities(id,installation_id,base_url,epoch) VALUES($1,$2,'http://127.0.0.1:1',1)").bind(authority).bind(installation).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES($1,$2,$3,'fixture-owner')").bind(tenant).bind(user).bind(authority).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,'project','fixture-project')").bind(binding).bind(tenant).bind(repo).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$4,$5,$6,false,now()+interval '30 days')").bind(Uuid::new_v4()).bind(binding).bind(actor).bind(Uuid::new_v4()).bind(&scope.capabilities).bind(&scope.sensitivities).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode) VALUES($1,true,ARRAY[1,1,1],1,true,'learn')").bind(binding).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_job_egress(binding_id,model_allowed,cloud_allowed) VALUES($1,true,false)").bind(binding).execute(&pool).await.unwrap();
    let fence = Fence {
        policy_epochs: vec![1, 1, 1],
        permission_revision: 1,
        deletion_watermark: 0,
        mode: Mode::Learn,
        paused: false,
    };
    let mut record = domain::tests::record();
    record.sensitivity = "normal".into();
    record.applicability = Applicability::Project {
        repository_id: repo,
    };
    record.pinned = false;
    record.read_only = false;
    record.aliases.clear();
    record.originating_candidate_id = None;
    record.content="Scratch databases depend on isolated services; shared validation is rejected for live hosts.".into();
    let graph = Graph::new(pool.clone(), AuthoritySelection::OwnedFixture);
    let reference = Reference {
        scope: scope.clone(),
        fence: fence.clone(),
        egress_revision: 1,
        workspace_id: None,
        observation_id: None,
        purpose: Purpose::Learning,
        sources: vec![],
    };
    let mut f = Fixture {
        _scratch: scratch,
        pool,
        graph,
        scope,
        fence,
        reference,
        record,
    };
    f.reference.sources = vec![f.add(f.record.clone()).await];
    f
}
impl Fixture {
    async fn add(&self, record: Record) -> SourceRef {
        self.add_session(record, "synthetic-run").await
    }
    async fn add_session(&self, record: Record, session: &str) -> SourceRef {
        let incarnation = Uuid::new_v4();
        let r = SourceRef {
            family: "items".into(),
            id: record.id.clone(),
            revision: record.revision,
            lineage: record.lineage_id,
            incarnation,
        };
        self.graph
            .store
            .import_fixture(
                &self.scope,
                &self.fence,
                FixturePage {
                    schema: domain::FIXTURE_SCHEMA.into(),
                    source_revision: domain::SOURCE_REVISION.into(),
                    snapshot_revision: 1,
                    deletion_watermark: 0,
                    items: vec![Version {
                        record: record.clone(),
                        sources: vec![Source {
                            id: format!("src_{incarnation}"),
                            incarnation_id: incarnation,
                            source_type: "run".into(),
                            source_id: session.into(),
                            trust_tier: "owner".into(),
                            source_authority: "owner".into(),
                            excerpt_ref: None,
                            evidence_note: None,
                            metadata: json!({}),
                            created_at: record.created_at,
                            extensions: Default::default(),
                        }],
                        recorded_until: None,
                        successor_id: None,
                    }],
                    erased: vec![],
                    next_after: None,
                },
            )
            .await
            .unwrap();
        r
    }
    async fn seed(&self, r: &Reference, names: &[&str]) {
        let mut a = self
            .graph
            .store
            .access(&r.scope, &r.fence, "remember", true)
            .await
            .unwrap();
        let mut evidence = load(&mut a.tx, r).await.unwrap();
        for e in &mut evidence {
            e.names = names.iter().map(|s| entity(s)).collect();
        }
        Graph::apply(&mut a.tx, r, None, &evidence).await.unwrap();
        a.commit().await.unwrap();
    }
    async fn page(&self, q: Query, route: &str) -> Value {
        self.graph
            .page(&self.scope, &self.fence, q, route)
            .await
            .unwrap()
    }
    async fn id(&self, name: &str) -> Uuid {
        sqlx::query_scalar("SELECT id FROM memory_graph_entities WHERE binding_id=$1 AND canonical_name=$2 AND merged_into IS NULL").bind(self.scope.binding_id).bind(name).fetch_one(&self.pool).await.unwrap()
    }
    async fn erase(&self, source: &SourceRef) -> Uuid {
        let ledger = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id,source_incarnation) VALUES($1,$2,$3,1,$4,$5)").bind(self.scope.tenant_id).bind(self.scope.binding_id).bind(ledger).bind(source.lineage).bind(source.incarnation).execute(&self.pool).await.unwrap();
        ledger
    }
}
fn entity(name: &str) -> EntityInput {
    EntityInput {
        name: name.into(),
        kind: Some("service".into()),
        aliases: vec![],
    }
}
fn skip() -> bool {
    crate::db::test_support::skip_in_runtime_role_pass()
}
#[test]
fn normalization_retains_source_vocabulary_and_rejects_secret_or_bad_output() {
    assert_eq!(key("Reports Feature / V2").unwrap(), "reports-feature-v2");
    for name in ["", "Authorization: Bearer synthetic_credential_for_graph"] {
        assert!(entity(name).normalized().is_err());
    }
    let mut n = entity("Database");
    n.aliases = vec!["Scratch DB".into(), "scratch-db".into()];
    assert_eq!(n.normalized().unwrap().aliases.len(), 2);
    n.kind = Some("unsupported".into());
    assert!(n.normalized().is_err());
}
