//! Alarm evidence is independent of whether today's scheduler sweep ran yet.
use super::*;
use sqlx::{Postgres, Transaction};

// A full daily sample supports the 90% precision alarm. Smaller audits still
// run, retain every verdict and archive failed midband items as before.
pub(super) const MIN_PRECISION_SAMPLE: u64 = 10;
pub(super) fn low_precision(report: &Value) -> bool {
    report["independent"] == true
        && report["sample_size"].as_u64().unwrap_or(0) >= MIN_PRECISION_SAMPLE
        && report["precision"].as_f64().is_some_and(|p| p < 0.9)
}

pub(in crate::memory) async fn candidates(
    tx: &mut Transaction<'static, Postgres>,
    binding: Uuid,
    sensitivities: &[String],
) -> Result<Vec<(String, OffsetDateTime)>> {
    Ok(sqlx::query_as(include_str!("audit_candidates.sql"))
        .bind(binding)
        .bind(sensitivities)
        .fetch_all(&mut **tx)
        .await?)
}

pub(super) async fn states(
    tx: &mut Transaction<'static, Postgres>,
    binding: Uuid,
    now: OffsetDateTime,
) -> Result<[(&'static str, bool); 2]> {
    let mut unavailable = false;
    let mut imprecise = false;
    // A blocked grant/handler/egress is a real unavailable audit, not an opt-out.
    // Only the owner's schedule and learning controls decide expectation.
    let scope: Option<Value> = sqlx::query_scalar(
        "SELECT q.scope FROM memory_quality_schedules q JOIN memory_item_store_state st USING(binding_id) WHERE q.binding_id=$1 AND q.enabled AND st.mode='learn' AND NOT st.paused AND st.restore_ready AND NOT coalesce((q.scope->>'read_only')::boolean,false)",
    )
    .bind(binding)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(scope) = scope {
        let sensitivities: Vec<String> = serde_json::from_value(scope["sensitivities"].clone())?;
        let items = candidates(tx, binding, &sensitivities).await?;
        if !items.is_empty() {
            let audit: Option<(OffsetDateTime, Value)> = sqlx::query_as(
                "SELECT created_at,report FROM memory_promotion_audits WHERE binding_id=$1 AND report IS NOT NULL AND created_at<=$2 AND created_at>$2::timestamptz-interval '7 days' ORDER BY created_at DESC,job_id DESC LIMIT 1",
            )
            .bind(binding)
            .bind(now)
            .fetch_optional(&mut **tx)
            .await?;
            // Allow a newly eligible corpus one daily scheduling cycle. Missing
            // audits still alarm after that grace; UTC midnight is not a failure.
            unavailable = audit.is_none()
                && items
                    .iter()
                    .any(|(_, at)| *at <= now - time::Duration::days(1));
            if let Some((_, report)) = &audit {
                imprecise = low_precision(report);
            }
            // A terminal newer attempt is genuine even with a recent good audit.
            // Queued/running work retains its daily grace and seven-day freshness.
            let failed: bool = sqlx::query_scalar(
                "SELECT coalesce((SELECT state IN ('failed','cancelled') FROM memory_jobs WHERE binding_id=$1 AND kind='memory.auto_promotion_audit' AND created_at<=$2 AND created_at>$2::timestamptz-interval '7 days' AND ($3::timestamptz IS NULL OR updated_at>$3) ORDER BY created_at DESC,id DESC LIMIT 1),false)",
            )
            .bind(binding)
            .bind(now)
            .bind(audit.as_ref().map(|(at, _)| *at))
            .fetch_one(&mut **tx)
            .await?;
            unavailable |= failed;
        }
    }
    Ok([
        ("promotion_audit_unavailable", unavailable),
        ("promotion_audit_low_precision", imprecise),
    ])
}
