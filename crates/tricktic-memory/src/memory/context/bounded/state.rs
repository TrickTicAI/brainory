use super::*;

pub(super) fn identity(a: &Access, q: &ComposeRequest) -> Result<String> {
    let boundary = q.bounded_recall.as_ref().ok_or(Error::Invalid)?;
    a.request_mac(
        &json!({"task":boundary.task_id,"scope":a.scope,"fence":a.fence,
        "source":q.source_id,"observation":q.observation_id,"trigger":boundary.trigger,
        "sensitivities":q.allowed_sensitivities}),
    )
}
/// Called even for disabled/no-task boundaries so old work loses authority.
pub(in crate::memory::context) async fn observe(a: &mut Access, q: &ComposeRequest) -> Result<()> {
    let Some(b) = &q.bounded_recall else {
        return Ok(());
    };
    let session = q.session_id.ok_or(Error::Invalid)?;
    if b.sequence < 0 {
        return Err(Error::Invalid);
    }
    let mac = identity(a, q)?;
    let row: Option<String> = sqlx::query_scalar("INSERT INTO memory_bounded_sessions(tenant_id,actor_id,session_id,sequence,task_mac) VALUES($1,$2,$3,$4,$5) ON CONFLICT(tenant_id,actor_id,session_id) DO UPDATE SET sequence=excluded.sequence,task_mac=excluded.task_mac WHERE memory_bounded_sessions.sequence<excluded.sequence OR (memory_bounded_sessions.sequence=excluded.sequence AND memory_bounded_sessions.task_mac=excluded.task_mac) RETURNING task_mac")
        .bind(a.scope.tenant_id).bind(a.scope.actor_id).bind(session).bind(b.sequence).bind(mac).fetch_optional(&mut *a.tx).await?;
    if row.is_none() {
        return Err(Error::Conflict);
    }
    Ok(())
}
pub(in crate::memory::context) async fn current(a: &mut Access, q: &ComposeRequest) -> Result<()> {
    if q.bounded_recall.is_none() {
        return Ok(());
    }
    let mac = identity(a, q)?;
    let valid: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_bounded_sessions WHERE tenant_id=$1 AND actor_id=$2 AND session_id=$3 AND task_mac=$4)")
        .bind(a.scope.tenant_id).bind(a.scope.actor_id).bind(q.session_id).bind(mac).fetch_one(&mut *a.tx).await?;
    if !valid {
        return Err(Error::Conflict);
    }
    Ok(())
}
pub(super) async fn claim(a: &mut Access, q: &ComposeRequest) -> Result<Option<Uuid>> {
    current(a, q).await?;
    let mac = identity(a, q)?;
    Ok(sqlx::query_scalar("INSERT INTO memory_bounded_attempts(id,tenant_id,actor_id,session_id,task_mac) VALUES($1,$2,$3,$4,$5) ON CONFLICT(tenant_id,actor_id,session_id,task_mac) DO NOTHING RETURNING id")
        .bind(Uuid::new_v4()).bind(a.scope.tenant_id).bind(a.scope.actor_id).bind(q.session_id).bind(mac).fetch_optional(&mut *a.tx).await?)
}
