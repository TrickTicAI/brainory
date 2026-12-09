//! Content-free save latency and admission diagnostics shared by health/report.
use super::*;

/// Saves waiting longer than five minutes fail runtime health, even during a
/// provider pause: the pause explains the delay, it does not make it healthy.
pub const SAVE_SLO_SECONDS: i64 = 300;

pub(crate) async fn status(
    tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
    scope: &Scope,
) -> Result<Value> {
    let (waiting, oldest, age): (i64, Option<OffsetDateTime>, i64) = sqlx::query_as(
        "SELECT count(*),min(created_at),coalesce(extract(epoch FROM clock_timestamp()-min(created_at))::bigint,0) FROM memory_waiting_saves WHERE binding_id=$1",
    ).bind(scope.binding_id).fetch_one(&mut **tx).await?;
    let (pending, total, max): (i64, i64, i32) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM memory_jobs WHERE state IN ('queued','running') AND payload IS NOT NULL AND NOT memory_background_limited(binding_id,kind,checkpoint,id)),(SELECT count(*) FROM memory_jobs WHERE state IN ('queued','running') AND payload IS NOT NULL),max_pending FROM memory_job_limits WHERE singleton",
    ).fetch_one(&mut **tx).await?;
    let pauses: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('provider',p.provider,'paused_until',p.paused_until,'probe_until',p.probe_until,'reset_known',p.reset_known,'recovery_due',p.paused_until<=clock_timestamp() AND coalesce(p.probe_until<=clock_timestamp(),true)) FROM memory_background_accounts p LEFT JOIN memory_provider_account_credentials c ON c.tenant_id=p.tenant_id AND c.provider=p.provider WHERE p.tenant_id=$1 AND p.credential_revision=coalesce(c.revision,0) AND p.paused_until IS NOT NULL ORDER BY p.provider",
    ).bind(scope.tenant_id).fetch_all(&mut **tx).await?;
    let skips: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('kind',kind,'reason',reason,'count',skips,'last_seen',last_seen) FROM memory_job_admission_skips WHERE binding_id=$1 ORDER BY kind,reason",
    ).bind(scope.binding_id).fetch_all(&mut **tx).await?;
    Ok(json!({
        "status": if age > SAVE_SLO_SECONDS {"stalled"} else {"healthy"},
        "waiting_saves": waiting, "oldest_waiting_save_at": oldest.map(formatted),
        "oldest_waiting_save_seconds": age.max(0), "slo_seconds": SAVE_SLO_SECONDS,
        "queue": {"active":pending,"total_waiting":total,"ordinary_capacity":max,"save_reserved_capacity":32,"full":pending>=i64::from(max)},
        "account_pauses": pauses, "admission_skips":skips,
    }))
}
