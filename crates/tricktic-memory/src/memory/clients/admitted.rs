//! Transaction bodies for a caller that has already admitted memory.manage_clients.
//! These helpers neither authenticate callers nor open or commit transactions.
//! The caller must retain its authority guards until Access::commit completes.
//! No production or closed-state bootstrap admission is supplied here.
use super::*;
use crate::memory::store::items::Access;

pub(super) fn validate_home(s: &Scope, h: &AttestedHome) -> Result<()> {
    if (s.repository_id.is_none()
        && !matches!(s.scope_type.as_str(), "business_context" | "global_user"))
        || (s.scope_type == "global_user" && s.repository_id.is_some())
        || h.home.account.is_empty()
        || h.home.account.len() > 128
        || !h.home.path.starts_with('/')
        || h.home.path.len() > 4096
        || h.home.path.contains('\0')
    {
        return Err(Error::Invalid);
    }
    let url = reqwest::Url::parse(&h.authority_origin).map_err(|_| Error::Invalid)?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
        || !(url.scheme() == "https"
            || url.scheme() == "http"
                && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")))
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

/// Ordinary enrollment: a matching home returns its existing ID.
pub(in crate::memory) async fn enroll(a: &mut Access, h: AttestedHome) -> Result<Uuid> {
    enroll_inner(a, h, None).await
}

/// Roster preparation must pin both new and already enrolled home identities.
pub(super) async fn enroll_pinned(a: &mut Access, h: AttestedHome, expected: Uuid) -> Result<Uuid> {
    if expected.is_nil() {
        return Err(Error::Invalid);
    }
    enroll_inner(a, h, Some(expected)).await
}

async fn enroll_inner(a: &mut Access, h: AttestedHome, expected: Option<Uuid>) -> Result<Uuid> {
    validate_home(&a.scope, &h)?;
    let s = a.scope.clone();
    let existing: Option<(Uuid, Uuid, Value, String)> = sqlx::query_as("SELECT id,daemon_id,home,origin FROM memory_clients WHERE binding_id=$1 AND host_id=$2 AND NOT erased")
            .bind(s.binding_id).bind(h.host).fetch_optional(&mut *a.tx).await?;
    if let Some((id, daemon, home, origin)) = existing {
        if expected.is_some_and(|expected| expected != id)
            || daemon != h.daemon
            || home != serde_json::to_value(&h.home)?
            || origin != h.authority_origin
        {
            return Err(Error::Conflict);
        }
        return Ok(id);
    }
    let id = expected.unwrap_or_else(Uuid::new_v4);
    sqlx::query("INSERT INTO memory_clients(id,binding_id,host_id,daemon_id,owner_actor,home,origin) VALUES($1,$2,$3,$4,$5,$6,$7)")
            .bind(id).bind(s.binding_id).bind(h.host).bind(h.daemon).bind(s.actor_id)
            .bind(serde_json::to_value(h.home)?).bind(h.authority_origin).execute(&mut *a.tx).await?;
    a.advance().await?;
    Ok(id)
}

pub(in crate::memory) async fn request(
    a: &mut Access,
    host: Uuid,
    action: Action,
    revision: i64,
    key: &str,
) -> Result<Uuid> {
    if key.is_empty() || key.len() > 128 {
        return Err(Error::Invalid);
    }
    let s = a.scope.clone();
    let f = a.fence.clone();
    let row = sqlx::query(
        "SELECT * FROM memory_clients WHERE binding_id=$1 AND host_id=$2 AND NOT erased FOR UPDATE",
    )
    .bind(s.binding_id)
    .bind(host)
    .fetch_optional(&mut *a.tx)
    .await?
    .ok_or(Error::NotFound)?;
    let client: Uuid = row.try_get("id")?;
    let prior:Option<(Uuid,Uuid,String)>=sqlx::query_as("SELECT id,client_id,action FROM memory_client_commands WHERE binding_id=$1 AND actor_id=$2 AND request_key=$3")
            .bind(s.binding_id).bind(s.actor_id).bind(key).fetch_optional(&mut *a.tx).await?;
    if let Some((id, c, act)) = prior {
        if c != client || act != action_name(action) {
            return Err(Error::Conflict);
        }
        return Ok(id);
    }
    if row.try_get::<i64, _>("revision")? != revision {
        return Err(Error::Conflict);
    }
    if action != Action::Revoke && !row.try_get::<bool, _>("online")? {
        return Err(Error::Unavailable);
    }
    let generation = row.try_get::<i64, _>("generation")? + 1;
    match action {
        Action::Revoke => {
            credentials::revoke(a, client).await?;
            sqlx::query(
                "UPDATE memory_clients SET revoked=true,cleanup_complete=false WHERE id=$1",
            )
            .bind(client)
            .execute(&mut *a.tx)
            .await?;
        }
        Action::Rotate | Action::Install | Action::Repair => {
            let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_facade_grants WHERE id=$1 AND revoked_at IS NULL AND expires_at>clock_timestamp() AND security_authority_current(security_generation))")
                    .bind(row.try_get::<Option<Uuid>,_>("credential_id")?).fetch_one(&mut *a.tx).await?;
            if !valid || action == Action::Rotate {
                credentials::issue(a, client).await?;
            }
        }
        Action::Refresh => {}
    }
    // New generations supersede undelivered work and cannot restore a revoked key.
    sqlx::query(
        "UPDATE memory_client_commands SET state='failed' WHERE client_id=$1 AND state='pending'",
    )
    .bind(client)
    .execute(&mut *a.tx)
    .await?;
    sqlx::query("UPDATE memory_clients SET generation=$2,revision=revision+1 WHERE id=$1")
        .bind(client)
        .bind(generation)
        .execute(&mut *a.tx)
        .await?;
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_client_commands(id,client_id,binding_id,actor_id,request_key,action,generation,fence) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
            .bind(id).bind(client).bind(s.binding_id).bind(s.actor_id).bind(key)
            .bind(action_name(action)).bind(generation).bind(serde_json::to_value(&f)?).execute(&mut *a.tx).await?;
    a.advance().await?;
    Ok(id)
}

pub(in crate::memory) use super::admitted_io::{
    acknowledge, connection, delivery, delivery_failed, pending_delivery, receipt, status,
};
