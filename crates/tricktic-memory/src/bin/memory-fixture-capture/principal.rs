use super::*;
use memory_protocol::memory::{ActorKind, Mode};
pub(super) struct Principals {
    pub global: Scope,
    pub project: Scope,
    pub global_fence: Fence,
    pub project_fence: Fence,
    pub grants: Vec<Uuid>,
}
pub(super) async fn fence(pool: &PgPool, binding: Uuid) -> Result<Fence> {
    let row=sqlx::query("SELECT policy_epochs,permission_revision,deletion_watermark,mode,paused FROM memory_item_store_state WHERE binding_id=$1 AND fixture_only")
        .bind(binding).fetch_one(pool).await?;
    Ok(Fence {
        policy_epochs: row.try_get("policy_epochs")?,
        permission_revision: row.try_get("permission_revision")?,
        deletion_watermark: row.try_get("deletion_watermark")?,
        paused: row.try_get("paused")?,
        mode: match row.try_get::<String, _>("mode")?.as_str() {
            "learn" => Mode::Learn,
            "read_only" => Mode::ReadOnly,
            _ => Mode::Off,
        },
    })
}
pub(super) async fn bootstrap(
    pool: &PgPool,
    p: &Principal,
    capture_binding: Uuid,
    repository: Uuid,
    create: bool,
) -> Result<Principals> {
    guard::closed(pool).await?;
    let mut tx = pool.begin().await?;
    let total: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_item_store_state")
        .fetch_one(&mut *tx)
        .await?;
    if total != if create { 1 } else { 2 } {
        bail!("unexpected fixture binding inventory");
    }
    if create {
        sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,'project','capture_recovery_fixture')")
            .bind(capture_binding).bind(p.scope.tenant_id).bind(repository).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode,paused) VALUES($1,true,ARRAY[1,1,1],1,false,'off',true)")
            .bind(capture_binding).execute(&mut *tx).await?;
    }
    let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_facade_bindings b JOIN memory_item_store_state s ON s.binding_id=b.id WHERE b.id=$1 AND b.account_id=$2 AND b.repository_id=$3 AND b.scope_type='project' AND b.upstream_project_id='capture_recovery_fixture' AND b.revoked_at IS NULL AND s.fixture_only)")
        .bind(capture_binding).bind(p.scope.tenant_id).bind(repository).fetch_one(&mut *tx).await?;
    if !valid {
        bail!("capture binding differs");
    }
    let caps: Vec<String> = [
        "recall",
        "remember",
        "memory.inspect",
        "memory.manage_clients",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    let mut global = p.scope.clone();
    global.actor_id = Uuid::new_v4();
    global.grant_revision = 1;
    global.actor_kind = ActorKind::Owner;
    global.capabilities = caps;
    global.read_only = false;
    let mut project = global.clone();
    project.actor_id = Uuid::new_v4();
    project.binding_id = capture_binding;
    project.binding_revision = 1;
    project.repository_id = Some(repository);
    project.scope_type = "project".into();
    project.upstream_project_id = "capture_recovery_fixture".into();
    let mut grants = Vec::new();
    for scope in [&global, &project] {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$1,$4,$5,false,clock_timestamp()+interval '1 hour')")
            .bind(id).bind(scope.binding_id).bind(scope.actor_id).bind(&scope.capabilities).bind(&scope.sensitivities).execute(&mut *tx).await?;
        grants.push(id);
        sqlx::query("UPDATE memory_item_store_state SET policy_epochs[1]=policy_epochs[1]+1,mode=$2,paused=false,restore_ready=true WHERE binding_id=$1 AND fixture_only")
            .bind(scope.binding_id).bind(if scope.binding_id==capture_binding{"learn"}else{"read_only"}).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(Principals {
        global_fence: fence(pool, global.binding_id).await?,
        project_fence: fence(pool, project.binding_id).await?,
        global,
        project,
        grants,
    })
}
pub(super) async fn agent(pool: &PgPool, owner: &Scope, grant: Uuid) -> Result<Scope> {
    let row=sqlx::query("SELECT actor_id,revision,capabilities,sensitivities,read_only FROM memory_facade_grants WHERE id=$1 AND binding_id=$2 AND actor_kind='agent'")
        .bind(grant).bind(owner.binding_id).fetch_one(pool).await?;
    let mut scope = owner.clone();
    scope.actor_id = row.try_get("actor_id")?;
    scope.actor_kind = ActorKind::Agent;
    scope.grant_revision = row.try_get("revision")?;
    scope.capabilities = row.try_get("capabilities")?;
    scope.sensitivities = row.try_get("sensitivities")?;
    scope.read_only = row.try_get("read_only")?;
    if scope
        .capabilities
        .iter()
        .any(|c| c.starts_with("memory.manage_") || c == "memory.erase" || c == "memory.export")
    {
        bail!("agent privilege differs");
    }
    Ok(scope)
}
pub(super) async fn close(pool: &PgPool, p: &Principals, agent: Uuid) -> Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE memory_item_store_state SET policy_epochs[1]=policy_epochs[1]+1,mode='off',paused=true,restore_ready=false WHERE binding_id=ANY($1) AND fixture_only")
        .bind([p.global.binding_id,p.project.binding_id].as_slice()).execute(&mut *tx).await?;
    let mut ids = p.grants.clone();
    ids.push(agent);
    let n=sqlx::query("UPDATE memory_facade_grants SET revoked_at=clock_timestamp(),revision=revision+1 WHERE id=ANY($1) AND revoked_at IS NULL")
        .bind(&ids).execute(&mut *tx).await?.rows_affected();
    if n != 3 {
        bail!("fixture grant closure differs");
    }
    tx.commit().await?;
    guard::closed(pool).await
}
