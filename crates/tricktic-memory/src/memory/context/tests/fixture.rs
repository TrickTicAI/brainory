use super::*;
use crate::memory::{
    domain::{Applicability, Record},
    store::items::AuthoritySelection,
};
use memory_protocol::memory::ActorKind;
pub(super) struct Fixture {
    pub pool: sqlx::PgPool,
    pub store: ItemStore,
    pub context: Context,
    pub scope: Scope,
    pub fence: Fence,
    pub record: Record,
    pub grant: Uuid,
}
pub(super) async fn fixture() -> Fixture {
    fixture_with_pool(crate::db::test_support::test_pool().await.unwrap()).await
}
pub(super) async fn fixture_with_pool(pool: sqlx::PgPool) -> Fixture {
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
    sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode) VALUES($1,true,ARRAY[1,1,1],1,true,'read_only')").bind(binding).execute(&pool).await.unwrap();
    let fence = Fence {
        policy_epochs: vec![1, 1, 1],
        permission_revision: 1,
        deletion_watermark: 0,
        mode: Mode::ReadOnly,
        paused: false,
    };
    let mut record = crate::memory::domain::tests::record();
    record.provenance_completeness = crate::memory::domain::Completeness::Verified;
    record.applicability = Applicability::Project {
        repository_id: repo,
    };
    let store = ItemStore::new(pool.clone(), AuthoritySelection::OwnedFixture);
    Fixture {
        context: Context::new(store.clone()),
        pool,
        store,
        scope,
        fence,
        record,
        grant,
    }
}

impl Fixture {
    pub async fn source(&self, observation: Observation) -> Uuid {
        crate::memory::capture::Capture::new(self.store.clone())
            .register_attested(
                &self.scope,
                &self.fence,
                crate::memory::capture::AttestedSource {
                    session_id: Uuid::new_v4(),
                    observation,
                    agent: "codex".into(),
                    client_version: 1,
                    run_id: Some(Uuid::new_v4()),
                    incarnation: Uuid::new_v4(),
                    lineage: Uuid::new_v4(),
                    excluded: false,
                    internal: false,
                },
            )
            .await
            .unwrap()
    }
    pub fn observation(&self) -> Observation {
        Observation {
            id: Uuid::new_v4(),
            repository_id: self.scope.repository_id.unwrap(),
            workspace_id: Uuid::new_v4(),
            host_id: Uuid::new_v4(),
            commit_oid: Some("a".repeat(40)),
            branch_ref: Some("agent/same-name".into()),
            dirty: false,
            source_sequence: 1,
        }
    }
    pub fn request(&self) -> ComposeRequest {
        ComposeRequest {
            recall_composition: None,
            session_id: None,
            subject: TaskContextSubject::FreeText {
                text: "Fixture context".into(),
                path_hints: vec![],
            },
            repository: self.scope.upstream_project_id.clone(),
            profile: TaskContextBudgetProfile::Custom,
            max_tokens: 4000,
            as_of: None,
            source_id: None,
            observation_id: None,
            include_historical_workspaces: false,
            allowed_sensitivities: vec![],
            automatic: false,
            bounded_recall: None,
        }
    }
    pub async fn import(&self, records: Vec<Record>) {
        use crate::memory::{
            domain::{Source, Version, FIXTURE_SCHEMA, SOURCE_REVISION},
            store::items::fixture::FixturePage,
        };
        let items = records
            .into_iter()
            .map(|record| Version {
                sources: vec![Source {
                    id: format!("source-{}", record.id),
                    incarnation_id: Uuid::new_v4(),
                    source_type: "run".into(),
                    source_id: "legacy-run".into(),
                    trust_tier: "owner".into(),
                    source_authority: "owner".into(),
                    excerpt_ref: None,
                    evidence_note: None,
                    metadata: json!({}),
                    created_at: "2026-01-01T00:00:00Z".into(),
                    extensions: Default::default(),
                }],
                record,
                recorded_until: None,
                successor_id: None,
            })
            .collect();
        self.store
            .import_fixture(
                &self.scope,
                &self.fence,
                FixturePage {
                    schema: FIXTURE_SCHEMA.into(),
                    source_revision: SOURCE_REVISION.into(),
                    snapshot_revision: 1,
                    deletion_watermark: 0,
                    items,
                    erased: vec![],
                    next_after: None,
                },
            )
            .await
            .unwrap();
    }
}
impl Fixture {
    pub async fn references(&self) -> SourceRef {
        use crate::memory::reference::{self, parser};
        let identity = reference::Identity {
            repository_id: self.scope.repository_id.unwrap(),
            repository: "fixture/repo".into(),
            main_ref: "refs/heads/main".into(),
            board_ref: "refs/heads/board".into(),
        };
        let source = reference::References::from_store(self.store.clone())
            .register(&self.scope, &self.fence, identity)
            .await
            .unwrap();
        let commit = "a".repeat(40);
        let snapshot = Uuid::new_v4();
        let files=[parser::ReferenceSourceFile::new("crates/fixture/Cargo.toml","[package]\nname = \"fixture-context\"\n"),parser::ReferenceSourceFile::new("docs/specs/context.md","# Fixture context\n\nFixture context evidence."),parser::ReferenceSourceFile::new("migrations/001.sql","CREATE TABLE fixture_context (id uuid PRIMARY KEY);"),parser::ReferenceSourceFile::new("docs/decisions/001-context.md","# ADR 001: Fixture context\n\nStatus: Accepted\n\nFixture context decision."),parser::ReferenceSourceFile::new("orchestration/board/RS-CONTEXT.md","---\nid: RS-CONTEXT\ntitle: Fixture context\nstatus: in_progress\n---\n## Owns these paths\n- crates/fixture\n")];
        let batch = parser::build_reference_batch(&commit, &files, &[], &[]).unwrap();
        let commits = json!({"main":commit,"board":commit});
        sqlx::query("UPDATE memory_reference_sources SET observed=$2,observed_at=now(),observed_available=true WHERE id=$1").bind(source.id.parse::<Uuid>().unwrap()).bind(&commits).execute(&self.pool).await.unwrap();
        sqlx::query("INSERT INTO memory_reference_snapshots(id,source_id,source_revision,incarnation,lineage,commits,sections,coverage,published,deletion_watermark) VALUES($1,$2,1,$3,$4,$5,$6,'[]',true,0)").bind(snapshot).bind(source.id.parse::<Uuid>().unwrap()).bind(source.incarnation).bind(source.lineage).bind(commits).bind(json!(batch.sections.iter().map(|s|json!({"kind":s.kind,"status":s.status,"row_count":s.rows.len(),"edge_count":s.edges.len()})).collect::<Vec<_>>())).execute(&self.pool).await.unwrap();
        for r in batch.rows() {
            sqlx::query("INSERT INTO memory_reference_entries(snapshot_id,key,kind,source_path,payload) VALUES($1,$2,'row',$3,$4)").bind(snapshot).bind(&r.id).bind(&r.anchor.path).bind(json!(r)).execute(&self.pool).await.unwrap();
        }
        source
    }
}
