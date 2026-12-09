use super::*;
use crate::memory::store::items::{AuthoritySelection, Confirmation};
use memory_protocol::memory::Mode;
use sha2::Digest;
use sqlx::PgPool;
pub(super) struct Fixture {
    pub(super) pool: PgPool,
    _scratch: crate::db::scratch::ScratchDatabase,
    pub(super) local: LocalSync,
    pub(super) scope: Scope,
    pub(super) fence: Fence,
}
pub(super) fn observation(f: &Fixture) -> Observation {
    Observation {
        id: Uuid::new_v4(),
        repository_id: f.scope.repository_id.unwrap(),
        workspace_id: Uuid::new_v4(),
        host_id: Uuid::new_v4(),
        commit_oid: Some("a".repeat(40)),
        branch_ref: Some("agent/fixture".into()),
        dirty: false,
        source_sequence: 1,
    }
}
pub(super) async fn register(f: &Fixture, o: Observation) -> Uuid {
    f.local
        .register_attested(
            &f.scope,
            &f.fence,
            AttestedRoot {
                observation: o,
                directory: "/fixture/home/.claude/projects/project/memory".into(),
                workspace_root: "/fixture/repo".into(),
                directory_file_id: "1:2:1000".into(),
                owner_authorized: true,
            },
        )
        .await
        .unwrap()
}
pub(super) fn file(content: &str) -> File {
    File {
        source_sha256: hex::encode(sha2::Sha256::digest(content.as_bytes())),
        title: "Owner notes".into(),
        summary: "Useful constraints".into(),
        content: content.into(),
        memory_type: "project".into(),
    }
}
pub(super) async fn admitted(f: &Fixture, root: Uuid, name: &str, review: bool) -> Value {
    f.local
        .admit(
            &f.scope,
            &f.fence,
            PathRequest {
                root_id: root,
                path: format!("/fixture/home/.claude/projects/project/memory/{name}"),
                review,
            },
        )
        .await
        .unwrap()
}
pub(super) async fn input(
    f: &Fixture,
    root: Uuid,
    name: &str,
    body: Option<File>,
    review: bool,
) -> Input {
    let v = admitted(f, root, name, review).await;
    Input {
        admission_id: v["admission_id"].as_str().unwrap().parse().unwrap(),
        file: body,
        include_user: false,
        dedupe: None,
    }
}
pub(super) async fn review(f: &Fixture, input: Input, key: &str) -> Receipt {
    let preview = f
        .local
        .preview(&f.scope, &f.fence, input.clone())
        .await
        .unwrap();
    f.local
        .apply(
            &f.scope,
            &f.fence,
            key,
            input,
            Some(Confirmation {
                preview_id: preview.id,
                digest: preview.digest,
            }),
        )
        .await
        .unwrap()
}
pub(super) async fn versions(f: &Fixture) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM memory_item_versions")
        .fetch_one(&f.pool)
        .await
        .unwrap()
}

pub(super) async fn fixture() -> Fixture {
    let (pool, scratch) = crate::db::scratch::ScratchDatabase::migrated("local").await;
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
            "memory.manage_content".into(),
            "memory.manage_clients".into(),
            "memory.inspect".into(),
            "memory.erase".into(),
        ],
        sensitivities: vec!["normal".into(), "internal".into()],
        read_only: false,
    };
    sqlx::query("INSERT INTO memory_facade_authorities(id,installation_id,base_url,epoch) VALUES($1,$2,'http://127.0.0.1:1',1)").bind(authority).bind(installation).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES($1,$2,$3,'fixture-owner')").bind(tenant).bind(user).bind(authority).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,'project','fixture-project')").bind(binding).bind(tenant).bind(repo).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$4,$5,$6,false,now()+interval '1 hour')").bind(Uuid::new_v4()).bind(binding).bind(actor).bind(Uuid::new_v4()).bind(&scope.capabilities).bind(&scope.sensitivities).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode) VALUES($1,true,ARRAY[1,1,1],1,true,'learn')").bind(binding).execute(&pool).await.unwrap();
    Fixture {
        _scratch: scratch,
        local: LocalSync::new(ItemStore::new(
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
