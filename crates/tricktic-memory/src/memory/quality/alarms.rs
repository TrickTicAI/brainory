//! Cheap operational alarms run independently of replay, tuning and models.
use super::schedule::alarm;
use super::*;

/// Alarms a blocked binding may retire without an owner grant.
const CURRENT_STATE_ALARMS: [&str; 10] = [
    "retrieval_insufficient_cases",
    "retrieval_partial",
    "retrieval_low_precision",
    "managed_cli_check_stale",
    "background_model_stalled",
    "background_account_limited",
    "capture_save_needs_review",
    "judge_latency_over_one_hour",
    "owner_review_waiting",
    "usefulness_judge_stalled",
];

/// The rules `alarm_states` could answer, and whether that was all of them.
pub(super) struct States {
    pub(super) codes: std::collections::BTreeMap<String, bool>,
    pub(super) complete: bool,
}

/// EX-309: one group of rules, on its own savepoint. A query that ran into the
/// time limit leaves its own alarms as they are and no longer stops the others.
macro_rules! group {
    ($tx:expr, $rules:expr, $answer:expr) => {{
        sqlx::query("SAVEPOINT quality_rules")
            .execute(&mut **$tx)
            .await?;
        match $answer.await {
            Ok(value) => {
                sqlx::query("RELEASE SAVEPOINT quality_rules")
                    .execute(&mut **$tx)
                    .await?;
                Some(value)
            }
            Err(Error::Unavailable) => {
                sqlx::query("ROLLBACK TO SAVEPOINT quality_rules")
                    .execute(&mut **$tx)
                    .await?;
                tracing::warn!(
                    rules = $rules,
                    "alarm rules did not finish; kept as they were"
                );
                None
            }
            Err(e) => return Err(e),
        }
    }};
}

impl Quality {
    /// Whether every rule was answered and stored. The rest keeps its last state.
    pub(in crate::memory) async fn refresh_alarms(
        &self,
        s: &Scope,
        f: &Fence,
        now: OffsetDateTime,
    ) -> Result<bool> {
        let store = &self.retrieval.store;
        let manage = "memory.manage_content";
        store.access(s, f, manage, true).await?.commit().await?;
        // Every save and lookup of this memory waits for the row that access
        // holds, so the rules are read before it is taken again to write.
        let mut read = store.context().pool().begin().await?;
        let started: OffsetDateTime = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&mut *read)
            .await?;
        let states = Self::alarm_states(&mut read, s.binding_id, now).await?;
        read.rollback().await?;
        let mut a = store.access(s, f, manage, true).await?;
        // Another sweep that changed an alarm since then has read newer records.
        let newer: Vec<String> = sqlx::query_scalar(
            "SELECT code FROM memory_quality_alarms WHERE binding_id=$1 AND changed_at>$2",
        )
        .bind(s.binding_id)
        .bind(started)
        .fetch_all(&mut *a.tx)
        .await?;
        let mut complete = states.complete;
        for (code, active) in states.codes {
            if newer.contains(&code) {
                // Which of the two is right is known when it is asked again.
                complete = false;
            } else {
                alarm(&mut a.tx, s.binding_id, &code, active).await?;
            }
        }
        a.commit().await?;
        Ok(complete)
    }

    // No owner grant remains on some idle bindings. This worker-only path
    // can retire existing alarms, never mint a grant, run a replay or expose
    // the underlying evidence. Keep unknown codes and still-valid incidents.
    pub(in crate::memory) async fn clear_resolved(
        context: &crate::memory::runtime_authority::RuntimeAuthority,
        binding: Uuid,
        now: OffsetDateTime,
    ) -> Result<()> {
        if !context.enabled() {
            return Err(Error::Unavailable);
        }
        let mut tx = context.pool().begin().await?;
        let active: Vec<String> = sqlx::query_scalar(
            "SELECT q.code FROM memory_quality_alarms q
             JOIN memory_item_store_state st USING(binding_id)
             JOIN memory_facade_bindings b ON b.id=q.binding_id
             JOIN memory_facade_accounts a ON a.id=b.account_id
             WHERE q.binding_id=$1 AND q.active AND st.fixture_only=$2 AND st.restore_ready
               AND b.revoked_at IS NULL AND a.revoked_at IS NULL ORDER BY q.code FOR UPDATE OF q",
        )
        .bind(binding)
        .bind(context.fixture())
        .fetch_all(&mut *tx)
        .await?;
        // Only rules that read current state may retire an alarm here. Windowed
        // evidence (lookups, receipts, grades, audits) reads as healthy once a
        // broken binding stops producing traffic, so it waits for a grant.
        if active
            .iter()
            .any(|code| CURRENT_STATE_ALARMS.contains(&code.as_str()))
        {
            let states = Self::current_states(&mut tx, binding, now).await?;
            for code in active {
                if states.get(&code) == Some(&false) {
                    alarm(&mut tx, binding, &code, false).await?;
                }
            }
        }
        tx.commit().await?;
        Ok(())
    }

    pub(super) async fn alarm_states(
        tx: &mut AlarmTx,
        binding: Uuid,
        now: OffsetDateTime,
    ) -> Result<States> {
        let midnight = now.date().with_time(time::Time::MIDNIGHT).assume_utc();
        let current = group!(tx, "current", Self::current_states(tx, binding, now));
        let automatic = group!(tx, "automatic", Self::automatic_health(tx, binding, now));
        let reliability = group!(
            tx,
            "reliability",
            Self::reliability(tx, binding, midnight, now)
        );
        let audit = group!(tx, "audit", audit_status::states(tx, binding, now));
        let evidence = group!(tx, "evidence", Self::evidence_alarms(tx, binding, now));
        let complete = current.is_some()
            && automatic.is_some()
            && reliability.is_some()
            && audit.is_some()
            && evidence.is_some();
        let mut codes = current.unwrap_or_default();
        if let Some(automatic) = automatic {
            codes.insert(automatic::CODE.into(), automatic["near_empty"] == true);
        }
        for (code, active) in audit.into_iter().flatten() {
            codes.insert(code.into(), active);
        }
        if let Some((low, missing)) = evidence {
            codes.insert("injection_low_precision".into(), low);
            codes.insert("retrieval_no_data".into(), missing);
        }
        if let Some(reliability) = reliability {
            for (code, active) in reliability["alarms"].as_object().unwrap() {
                codes.insert(code.clone(), active == true);
            }
        }
        Ok(States { codes, complete })
    }

    /// `evidence_alarms`, or None when it ran into the time limit.
    pub(in crate::memory) async fn evidence_alarms_in_time(
        tx: &mut AlarmTx,
        binding: Uuid,
        now: OffsetDateTime,
    ) -> Result<Option<(bool, bool)>> {
        Ok(group!(
            tx,
            "evidence",
            Self::evidence_alarms(tx, binding, now)
        ))
    }

    /// Rules that test a current backlog or the latest recorded result. None of
    /// them reads as healthy merely because traffic or new evidence stopped.
    async fn current_states(
        tx: &mut AlarmTx,
        binding: Uuid,
        now: OffsetDateTime,
    ) -> Result<std::collections::BTreeMap<String, bool>> {
        let background = Self::background_status(tx, binding).await?;
        let owner_waiting:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_write_candidates WHERE binding_id=$1 AND payload IS NOT NULL AND status IN ('pending','deferred') AND (owner_action_required OR payload->>'owner_required'='true') AND created_at<$2::timestamptz-interval '24 hours' AND NOT EXISTS(SELECT 1 FROM memory_learning_queue q LEFT JOIN memory_jobs j ON j.id=q.job_id WHERE q.binding_id=memory_write_candidates.binding_id AND q.subject=memory_write_candidates.id AND q.kind='memory.agent_write_judge' AND q.payload @> '{\"automatic_decision\":true}' AND ((q.state='pending' AND q.expires_at>clock_timestamp()) OR (q.state='submitted' AND j.state IN ('queued','running','failed','cancelled')))))").bind(binding).bind(now).fetch_one(&mut **tx).await?;
        // The latest replay decides until a newer replay replaces it. Its age
        // alone never clears an incident: a stopped replay is not a clean one.
        let latest: Option<Value> = sqlx::query_scalar(
            "SELECT report FROM memory_quality_runs
          WHERE binding_id=$1 AND kind='live_v1' ORDER BY day DESC LIMIT 1",
        )
        .bind(binding)
        .fetch_optional(&mut **tx)
        .await?;
        let reason = latest.as_ref().and_then(schedule::replay_alarm);
        let mut states = std::collections::BTreeMap::new();
        for (code, active) in [
            ("retrieval_insufficient_cases", false),
            ("retrieval_partial", reason == Some("retrieval_partial")),
            (
                "retrieval_low_precision",
                reason == Some("retrieval_low_precision"),
            ),
            (
                "managed_cli_check_stale",
                Self::managed_cli_stale(tx, binding).await?,
            ),
            ("background_model_stalled", background["stalled"] == true),
            (
                "background_account_limited",
                background["paused_accounts"]
                    .as_array()
                    .is_some_and(|v| !v.is_empty()),
            ),
            (
                "capture_save_needs_review",
                Self::unsaved_capture_parts(tx, binding).await?,
            ),
            (
                "judge_latency_over_one_hour",
                Self::late_judges(tx, binding, now).await?,
            ),
            ("owner_review_waiting", owner_waiting),
            (
                "usefulness_judge_stalled",
                Self::usefulness_stalled(tx, binding, now).await?,
            ),
        ] {
            debug_assert!(CURRENT_STATE_ALARMS.contains(&code));
            states.insert(code.into(), active);
        }
        Ok(states)
    }
    async fn evidence_alarms(
        tx: &mut AlarmTx,
        binding: Uuid,
        now: OffsetDateTime,
    ) -> Result<(bool, bool)> {
        let day = now.date();
        let midnight = day.with_time(time::Time::MIDNIGHT).assume_utc();
        let inputs = Self::read_inputs(tx, binding, midnight, now).await?;
        let missing = sqlx::query_scalar(include_str!("missing_grades.sql"))
            .bind(binding)
            .bind(now)
            .fetch_one(&mut **tx)
            .await?;
        Ok((low_precision(&inputs), missing))
    }
    pub(super) async fn unsaved_capture_parts(tx: &mut AlarmTx, binding: Uuid) -> Result<bool> {
        Ok(
            sqlx::query_scalar(include_str!("unsaved_capture_parts.sql"))
                .bind(binding)
                .fetch_one(&mut **tx)
                .await?,
        )
    }
    pub(super) async fn late_judges(
        tx: &mut AlarmTx,
        binding: Uuid,
        now: OffsetDateTime,
    ) -> Result<bool> {
        Ok(sqlx::query_scalar("SELECT (SELECT enabled FROM memory_usefulness_grading WHERE singleton) AND EXISTS(SELECT 1 FROM memory_feedback_judge_queue q JOIN memory_retrieval_receipts r ON r.id=q.receipt_id WHERE q.binding_id=$1 AND memory_output_items(r) @> jsonb_build_array(jsonb_build_object('id',q.item_id,'revision',q.item_revision)) AND q.state IN ('pending','submitted') AND q.created_at<$2::timestamptz-interval '1 hour')").bind(binding).bind(now).fetch_one(&mut **tx).await?)
    }
    pub(super) async fn usefulness_stalled(
        tx: &mut AlarmTx,
        binding: Uuid,
        now: OffsetDateTime,
    ) -> Result<bool> {
        Ok(sqlx::query_scalar(include_str!("usefulness_stalled.sql"))
            .bind(binding)
            .bind(now)
            .fetch_one(&mut **tx)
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
