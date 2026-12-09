//! Cheap operational alarms run independently of replay, tuning and models.
use super::schedule::alarm;
use super::*;
impl Quality {
    pub(in crate::memory) async fn refresh_alarms(
        &self,
        s: &Scope,
        f: &Fence,
        now: OffsetDateTime,
    ) -> Result<()> {
        let mut a = self
            .retrieval
            .store
            .access(s, f, "memory.manage_content", true)
            .await?;
        Self::persist_operational_alarms(&mut a, now).await?;
        a.commit().await
    }
    pub(super) async fn persist_operational_alarms(
        a: &mut Access,
        now: OffsetDateTime,
    ) -> Result<()> {
        let day = now.date();
        let automatic = Self::automatic_health(a, now).await?;
        alarm(
            &mut a.tx,
            a.scope.binding_id,
            automatic::CODE,
            automatic["near_empty"] == true,
        )
        .await?;
        let reliability =
            Self::reliability(a, day.with_time(time::Time::MIDNIGHT).assume_utc(), now).await?;
        for (code, active) in reliability["alarms"].as_object().unwrap() {
            alarm(
                &mut a.tx,
                a.scope.binding_id,
                code,
                active.as_bool().unwrap_or(false),
            )
            .await?;
        }
        let inputs: Value = sqlx::query_scalar(include_str!("inputs.sql"))
            .bind(a.scope.binding_id)
            .bind(
                day.with_hms(0, 0, 0)
                    .map_err(|_| Error::Invalid)?
                    .assume_utc(),
            )
            .bind(now)
            .fetch_one(&mut *a.tx)
            .await?;
        alarm(
            &mut a.tx,
            a.scope.binding_id,
            "injection_low_precision",
            low_precision(&inputs),
        )
        .await?;
        let cli_stale = Self::managed_cli_stale(a).await?;
        alarm(
            &mut a.tx,
            a.scope.binding_id,
            "managed_cli_check_stale",
            cli_stale,
        )
        .await?;
        let background = Self::background_status(a).await?;
        alarm(
            &mut a.tx,
            a.scope.binding_id,
            "background_model_stalled",
            background["stalled"] == true,
        )
        .await?;
        alarm(
            &mut a.tx,
            a.scope.binding_id,
            "background_account_limited",
            background["paused_accounts"]
                .as_array()
                .is_some_and(|v| !v.is_empty()),
        )
        .await?;
        let unsaved = Self::unsaved_capture_parts(a).await?;
        alarm(
            &mut a.tx,
            a.scope.binding_id,
            "capture_save_needs_review",
            unsaved,
        )
        .await?;
        let late_judges = Self::late_judges(a, now).await?;
        let owner_waiting:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_write_candidates WHERE binding_id=$1 AND payload IS NOT NULL AND status IN ('pending','deferred') AND (owner_action_required OR payload->>'owner_required'='true') AND created_at<$2::timestamptz-interval '24 hours' AND NOT EXISTS(SELECT 1 FROM memory_learning_queue q LEFT JOIN memory_jobs j ON j.id=q.job_id WHERE q.binding_id=memory_write_candidates.binding_id AND q.subject=memory_write_candidates.id AND q.kind='memory.agent_write_judge' AND q.payload @> '{\"automatic_decision\":true}' AND ((q.state='pending' AND q.expires_at>clock_timestamp()) OR (q.state='submitted' AND j.state IN ('queued','running','failed','cancelled')))))").bind(a.scope.binding_id).bind(now).fetch_one(&mut *a.tx).await?;

        alarm(
            &mut a.tx,
            a.scope.binding_id,
            "judge_latency_over_one_hour",
            late_judges,
        )
        .await?;
        alarm(
            &mut a.tx,
            a.scope.binding_id,
            "owner_review_waiting",
            owner_waiting,
        )
        .await?;
        for (code, active) in audit_status::states(&mut a.tx, a.scope.binding_id, now).await? {
            alarm(&mut a.tx, a.scope.binding_id, code, active).await?;
        }

        let stalled = Self::usefulness_stalled(a, now).await?;
        alarm(
            &mut a.tx,
            a.scope.binding_id,
            "usefulness_judge_stalled",
            stalled,
        )
        .await?;
        Ok(())
    }
    pub(super) async fn unsaved_capture_parts(a: &mut Access) -> Result<bool> {
        Ok(
            sqlx::query_scalar(include_str!("unsaved_capture_parts.sql"))
                .bind(a.scope.binding_id)
                .fetch_one(&mut *a.tx)
                .await?,
        )
    }
    pub(super) async fn late_judges(a: &mut Access, now: OffsetDateTime) -> Result<bool> {
        Ok(sqlx::query_scalar("SELECT (SELECT enabled FROM memory_usefulness_grading WHERE singleton) AND EXISTS(SELECT 1 FROM memory_feedback_judge_queue WHERE binding_id=$1 AND state IN ('pending','submitted') AND created_at<$2::timestamptz-interval '1 hour')").bind(a.scope.binding_id).bind(now).fetch_one(&mut *a.tx).await?)
    }
    pub(super) async fn usefulness_stalled(a: &mut Access, now: OffsetDateTime) -> Result<bool> {
        Ok(sqlx::query_scalar(include_str!("usefulness_stalled.sql"))
            .bind(a.scope.binding_id)
            .bind(now)
            .fetch_one(&mut *a.tx)
            .await?)
    }
}
/// Alarm only on enough decided verdicts; unchecked items never raise it.
fn low_precision(inputs: &Value) -> bool {
    let q = scorecard::injection(&scorecard::evidence(inputs));
    q["enough"] == true
        && q["assessed_precision"]
            .as_f64()
            .is_some_and(|p| p < scorecard::PRECISION_FLOOR)
}
