use super::{error::Failure, identity::Principal};
use crate::db::PgPool;
use memory_protocol::{
    memory::{BindingView, Scope},
    Uuid,
};
use time::OffsetDateTime;

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    account_id: Uuid,
    repository_id: Option<Uuid>,
    scope_type: String,
    upstream_project_id: String,
    revision: i64,
    authority_id: Uuid,
    installation_id: Uuid,
    base_url: String,
    epoch: i64,
    upstream_owner_id: String,
    grant_id: Uuid,
    credential_id: Uuid,
    capabilities: Vec<String>,
    sensitivities: Vec<String>,
    read_only: bool,
    grant_revision: i64,
    expires_at: OffsetDateTime,
}
#[derive(Clone)]
pub(super) struct Binding {
    pub scope: Scope,
    pub base_url: String,
    pub grant_id: Uuid,
    pub credential_id: Uuid,
    pub expires_at: OffsetDateTime,
}
impl Binding {
    pub fn view(&self) -> BindingView {
        BindingView {
            scope: self.scope.clone(),
            expires_at: self.expires_at.unix_timestamp(),
        }
    }
}

const QUERY:&str="SELECT b.id,b.account_id,b.repository_id,b.scope_type,b.upstream_project_id,b.revision,a.authority_id,a.upstream_owner_id,v.installation_id,v.base_url,v.epoch,g.id AS grant_id,g.credential_id,g.capabilities,g.sensitivities,g.read_only,g.revision AS grant_revision,g.expires_at FROM memory_facade_bindings b JOIN memory_facade_accounts a ON a.id=b.account_id JOIN memory_facade_authorities v ON v.id=a.authority_id JOIN memory_facade_grants g ON g.binding_id=b.id WHERE a.user_id=$1 AND a.customer_id IS NOT DISTINCT FROM $2 AND g.actor_id=$3 AND g.actor_kind=$4 AND g.token_hash IS NOT DISTINCT FROM $5 AND g.security_generation=$6 AND security_authority_current(g.security_generation) AND a.revoked_at IS NULL AND v.revoked_at IS NULL AND b.revoked_at IS NULL AND g.revoked_at IS NULL AND g.expires_at>clock_timestamp()";
pub(super) async fn bindings(pool: &PgPool, p: &Principal) -> Result<Vec<Binding>, Failure> {
    let kind = match p.kind {
        memory_protocol::memory::ActorKind::Owner => "owner",
        memory_protocol::memory::ActorKind::Agent => "agent",
    };
    let rows: Vec<Row> = sqlx::query_as(QUERY)
        .bind(p.user)
        .bind(p.customer)
        .bind(p.actor)
        .bind(kind)
        .bind(&p.token_hash)
        .bind(p.generation)
        .fetch_all(pool)
        .await
        .map_err(|_| Failure::unavailable())?;
    if rows
        .iter()
        .any(|r| r.scope_type == "global_user" && r.upstream_project_id != r.upstream_owner_id)
    {
        return Err(Failure::denied());
    }
    Ok(rows
        .into_iter()
        .map(|r| Binding {
            scope: Scope {
                tenant_id: r.account_id,
                actor_id: p.actor,
                installation_id: r.installation_id,
                authority_id: r.authority_id,
                authority_epoch: r.epoch,
                binding_id: r.id,
                binding_revision: r.revision,
                repository_id: r.repository_id,
                scope_type: r.scope_type,
                upstream_owner_id: r.upstream_owner_id,
                upstream_project_id: r.upstream_project_id,
                actor_kind: p.kind.clone(),
                grant_revision: r.grant_revision,
                capabilities: r.capabilities,
                sensitivities: r.sensitivities,
                read_only: r.read_only,
            },
            base_url: r.base_url,
            grant_id: r.grant_id,
            credential_id: r.credential_id,
            expires_at: r.expires_at,
        })
        .collect())
}
pub(super) async fn load(pool: &PgPool, p: &Principal, id: Uuid) -> Result<Binding, Failure> {
    bindings(pool, p)
        .await?
        .into_iter()
        .find(|b| b.scope.binding_id == id)
        .ok_or_else(|| Failure::new(axum::http::StatusCode::NOT_FOUND, "not_found"))
}
pub(super) async fn audit(
    pool: &PgPool,
    b: &Binding,
    id: Uuid,
    operation: &str,
    outcome: &str,
) -> Result<(), Failure> {
    let mut tx = pool.begin().await.map_err(|_| Failure::unavailable())?;
    sqlx::query(
        "DELETE FROM memory_facade_audit WHERE created_at<clock_timestamp()-interval '30 days'",
    )
    .execute(&mut *tx)
    .await
    .map_err(|_| Failure::unavailable())?;
    sqlx::query("INSERT INTO memory_facade_audit(request_id,grant_id,operation,outcome) VALUES($1,$2,$3,$4) ON CONFLICT(request_id) DO UPDATE SET outcome=excluded.outcome")
        .bind(id).bind(b.grant_id).bind(operation).bind(outcome).execute(&mut *tx).await.map_err(|_|Failure::unavailable())?;
    tx.commit().await.map_err(|_| Failure::unavailable())
}
pub(super) async fn revoke(
    pool: &PgPool,
    p: &Principal,
    b: &Binding,
    revision: i64,
) -> Result<(), Failure> {
    if p.kind != memory_protocol::memory::ActorKind::Owner
        || b.scope.read_only
        || !b
            .scope
            .capabilities
            .iter()
            .any(|c| c == "memory.manage_policy")
    {
        return Err(Failure::denied());
    }
    // Only this actor's grant is revoked. Account-wide revocation is separately
    // provisioned; a browser cannot rewrite a tenant/authority/project mapping.
    let result=sqlx::query("UPDATE memory_facade_grants SET revoked_at=clock_timestamp(),revision=revision+1 WHERE id=$1 AND revision=$2 AND revoked_at IS NULL AND expires_at>clock_timestamp() AND security_authority_current(security_generation)")
        .bind(b.grant_id).bind(revision).execute(pool).await.map_err(|_|Failure::unavailable())?;
    if result.rows_affected() != 1 {
        return Err(Failure::new(
            axum::http::StatusCode::CONFLICT,
            "revision_conflict",
        ));
    }
    Ok(())
}
