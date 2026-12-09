use super::*;
use crate::memory::jobs::family::Family;
use crate::memory::{
    jobs::{processing::reference_refresh, registry::Registry},
    ports::{Permit, Repository},
    store::items::AuthoritySelection,
};
use memory_protocol::memory::{jobs::Purpose, ActorKind, Mode};
use std::path::Path;
mod bound;
mod git_objects;
mod lifecycle;
mod provenance;
mod workflow;
struct TestRoot(std::path::PathBuf);
impl TestRoot {
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
struct Fixture {
    pool: PgPool,
    _scratch: crate::db::scratch::ScratchDatabase,
    refs: References,
    scope: Scope,
    fence: Fence,
    root: TestRoot,
    checkout: git::Checkout,
    worker: jobs::Worker,
    source: SourceRef,
}
async fn fixture() -> Fixture {
    let (pool, scratch) = crate::db::scratch::ScratchDatabase::migrated("reference").await;
    let user: Uuid = sqlx::query_scalar(
        "INSERT INTO users(display_name) VALUES('synthetic reference owner') RETURNING id",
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
    let root = TestRoot(std::env::temp_dir().join(format!("rs-reference-{}", Uuid::new_v4())));
    std::fs::create_dir(&root.0).unwrap();
    let path = root.path().join("repo");
    std::fs::create_dir(&path).unwrap();
    git_cmd(&path, &["init", "-b", "main"]);
    git_cmd(&path, &["config", "user.name", "Synthetic Owner"]);
    git_cmd(&path, &["config", "user.email", "fixture@example.invalid"]);
    for (name,content) in [
        ("crates/fixture/Cargo.toml","[package]\nname = \"remote-session-fixture\"\n"),
        ("crates/remote-session-server/src/routes.rs","pub fn router() { Router::new().route(\"/fixture\", get(handler)).merge(leaf::router()) }\nmod leaf;"),
        ("crates/remote-session-server/src/routes/leaf.rs","pub fn router() {Router::new().route(\"/child\", post(create))}"),
        ("migrations/001.sql","CREATE TABLE fixture (id uuid PRIMARY KEY, title text NOT NULL);"),
        ("docs/specs/fixture.md","# Fixture contract\n\nA synthetic contract for isolated fixtures."),
        ("crates/remote-session-protocol/src/fixture.rs","pub struct TestRoot(std::path::PathBuf);
impl TestRoot {fn path(&self)->&Path{&self.0}}
impl Drop for TestRoot {fn drop(&mut self){let _=std::fs::remove_dir_all(&self.0);}}
struct Fixture { pub id: String }"),
        ("docs/decisions/001-fixture.md","# ADR 001: Fixture\n\nStatus: Accepted\n\nSynthetic source decision."),
        ("orchestration/board/EXR-01.md","---\nid: EXR-01\ntitle: Fixture board card\nstatus: backlog\ndepends_on: []\n---\n## Owns these paths\n- crates/fixture\n")
    ] {write(&path,name,content);}
    git_cmd(&path, &["add", "."]);
    git_cmd(&path, &["commit", "-m", "Fixture commit #42"]);
    git_cmd(&path, &["branch", "board"]);
    let refs = References::new(pool.clone(), AuthoritySelection::OwnedFixture);
    let identity = Identity {
        repository_id: repo,
        repository: "synthetic/repo".into(),
        main_ref: "refs/heads/main".into(),
        board_ref: "refs/heads/board".into(),
    };
    let source = refs
        .register(&scope, &fence, identity.clone())
        .await
        .unwrap();
    let checkout = git::Checkout::authorized(&path, root.path(), &scope, identity).unwrap();
    let mut registry = Registry::default();
    reference_refresh::register(&mut registry, Arc::new(checkout.clone())).unwrap();
    let worker = jobs::Worker::new(pool.clone(), AuthoritySelection::OwnedFixture, registry);
    Fixture {
        _scratch: scratch,
        pool,
        refs,
        scope,
        fence,
        root,
        checkout,
        worker,
        source,
    }
}
fn skip() -> bool {
    crate::db::test_support::skip_in_runtime_role_pass()
}
fn git_cmd(path: &Path, args: &[&str]) -> String {
    let o = std::process::Command::new("git")
        .arg("-C")
        .arg(path)
        .args(args)
        .output()
        .unwrap();
    assert!(o.status.success(), "fixture git failed");
    String::from_utf8(o.stdout).unwrap().trim().to_owned()
}
fn write(root: &Path, path: &str, content: &str) {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}
impl Fixture {
    fn reference(&self) -> Reference {
        Reference {
            scope: self.scope.clone(),
            fence: self.fence.clone(),
            egress_revision: 0,
            workspace_id: None,
            observation_id: None,
            purpose: Purpose::Learning,
            sources: vec![self.source.clone()],
        }
    }
    async fn queue(&self) -> Uuid {
        self.refs
            .observe(&self.scope, &self.fence, &self.checkout)
            .await
            .unwrap();
        self.refs
            .refresh(
                &self.scope,
                &self.fence,
                Uuid::new_v4(),
                self.source.revision,
                &self.worker,
            )
            .await
            .unwrap()["receipt_id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap()
    }
    async fn finish(&self, id: Uuid) {
        for _ in 0..100 {
            let r = self
                .worker
                .status(&self.scope, &self.fence, id)
                .await
                .unwrap();
            if r.state == "succeeded" {
                return;
            }
            assert_ne!(r.state, "failed", "{r:?}");
            assert!(self.worker.run_one().await.unwrap());
        }
        panic!("bounded fixture refresh did not finish");
    }
}
