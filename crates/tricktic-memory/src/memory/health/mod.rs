//! EX-13: a binding's memory health and corpus stats, in the source shapes the
//! ADE Health and Overview pages read. Every value is computed when asked, from
//! this service's own records under the grant's read access; nothing is cached
//! and no memory content is returned.
use crate::memory::store::items::{formatted, ItemStore, Result};
use memory_protocol::memory::{Fence, Mode, Scope};
use serde_json::{json, Map, Value};
use time::OffsetDateTime;
pub(crate) mod judging;
#[cfg(test)]
mod refusal_tests;
mod refusals;

/// Default alarm settings, used until the owner saves their own for a binding
/// (EX-67: `PUT /health/config`, stored in `memory_health_config`).
pub const STALE_AFTER_HOURS: i64 = 24;
const BANNER_SNOOZE_HOURS: i64 = 24;
const RENOTIFY_AFTER_HOURS: i64 = 24;
/// Every stored alarm duration is between 1 hour and 30 days.
const MAX_HOURS: i64 = 720;
/// A worker heartbeat older than this means no worker is running.
const WORKER_LIVENESS_SECONDS: i64 = 45;
/// Owner-required candidates waiting longer than this need attention.
const REVIEW_SLO_DAYS: i64 = 7;
/// Failed learning jobs in this window degrade the pipeline.
const JOB_FAILURE_WINDOW_HOURS: i64 = 24;

pub struct Health {
    store: ItemStore,
}

/// A binding's alarm settings and their revision (0 = defaults, never saved).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AlarmConfig {
    pub enabled: bool,
    pub stale_after_hours: i64,
    pub banner_snooze_hours: i64,
    pub renotify_after_hours: i64,
    pub revision: i64,
}
impl Default for AlarmConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            stale_after_hours: STALE_AFTER_HOURS,
            banner_snooze_hours: BANNER_SNOOZE_HOURS,
            renotify_after_hours: RENOTIFY_AFTER_HOURS,
            revision: 0,
        }
    }
}
/// `PUT /health/config`. Omitted durations keep their current value.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AlarmChange {
    pub enabled: bool,
    pub stale_after_hours: i64,
    #[serde(default)]
    pub banner_snooze_hours: Option<i64>,
    #[serde(default)]
    pub renotify_after_hours: Option<i64>,
    /// Must equal the header revision when both are sent.
    #[serde(default)]
    pub expected_revision: Option<i64>,
}
async fn alarm_config(
    tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
    binding: memory_protocol::Uuid,
) -> Result<AlarmConfig> {
    let row: Option<(bool, i32, i32, i32, i64)> = sqlx::query_as("SELECT enabled,stale_after_hours,banner_snooze_hours,renotify_after_hours,revision FROM memory_health_config WHERE binding_id=$1")
        .bind(binding).fetch_optional(&mut **tx).await?;
    Ok(row.map_or_else(
        AlarmConfig::default,
        |(enabled, stale, snooze, renotify, revision)| AlarmConfig {
            enabled,
            stale_after_hours: stale.into(),
            banner_snooze_hours: snooze.into(),
            renotify_after_hours: renotify.into(),
            revision,
        },
    ))
}
/// Whether this grant may change the alarm settings.
fn configurable(scope: &Scope) -> bool {
    scope.actor_kind == memory_protocol::memory::ActorKind::Owner
        && !scope.read_only
        && scope
            .capabilities
            .iter()
            .any(|c| c == "memory.manage_content")
}

struct Reason {
    code: &'static str,
    component: &'static str,
    observed_at: Option<OffsetDateTime>,
    message: String,
}

impl Health {
    pub fn new(store: ItemStore) -> Self {
        Self { store }
    }

    /// `GET /api/v1/memory/health`. Messages are fixed templates with counts;
    /// they are still returned only with `include_diagnostics=true`.
    pub async fn health(
        &self,
        scope: &Scope,
        fence: &Fence,
        include_diagnostics: bool,
    ) -> Result<Value> {
        let mut a = self
            .store
            .access(scope, fence, "memory.inspect", false)
            .await?;
        let now: OffsetDateTime = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&mut *a.tx)
            .await?;
        let config = alarm_config(&mut a.tx, scope.binding_id).await?;
        let stale_after_hours = config.stale_after_hours;
        let window = time::Duration::hours(stale_after_hours);
        let binding = scope.binding_id;
        let worker: Option<OffsetDateTime> = sqlx::query_scalar(
            "SELECT max(last_seen) FROM memory_runtime_heartbeats WHERE component='worker'",
        )
        .fetch_one(&mut *a.tx)
        .await?;
        // Silence tracks lookup activity, including normal abstention. A hook
        // counts as a delivery only when its client confirmed nonempty output.
        let (lookups, last_lookup, first_injection, injections, last_injection): (
            i64, Option<OffsetDateTime>, Option<OffsetDateTime>, i64, Option<OffsetDateTime>,
        ) = sqlx::query_as("SELECT count(*) FILTER (WHERE created_at>$2),max(created_at),min(created_at),
           count(*) FILTER (WHERE created_at>$2 AND delivered),max(created_at) FILTER (WHERE delivered)
           FROM (SELECT r.created_at,NOT r.hook OR cardinality(r.emitted_positions)>0 AND jsonb_array_length(memory_output_items(r))>0 AS delivered
              FROM memory_retrieval_receipts r WHERE binding_id=$1 AND purpose='recall'
                AND traffic IS NULL AND NOT invalidated AND NOT withheld) t")
            .bind(binding).bind(now - window).fetch_one(&mut *a.tx).await?;
        // Captured session work from ordinary (not internal or excluded) sources.
        let (activity, last_activity, first_activity): (
            i64,
            Option<OffsetDateTime>,
            Option<OffsetDateTime>,
        ) = sqlx::query_as("SELECT count(*) FILTER (WHERE h.created_at>$2),max(h.created_at),min(h.created_at) FROM memory_capture_handoffs h JOIN memory_capture_sources s ON s.id=h.source_id WHERE s.binding_id=$1 AND NOT s.internal AND NOT s.excluded")
            .bind(binding).bind(now - window).fetch_one(&mut *a.tx).await?;
        let first_item: Option<OffsetDateTime> = sqlx::query_scalar(
            "SELECT min(created_at) FROM memory_item_versions WHERE binding_id=$1",
        )
        .bind(binding)
        .fetch_one(&mut *a.tx)
        .await?;
        let (pending, overdue, oldest_pending): (i64, i64, Option<OffsetDateTime>) = sqlx::query_as("SELECT count(*),count(*) FILTER (WHERE created_at<$2),min(created_at) FROM memory_write_candidates WHERE binding_id=$1 AND status IN ('pending','deferred')")
            .bind(binding).bind(now - time::Duration::days(REVIEW_SLO_DAYS)).fetch_one(&mut *a.tx).await?;
        let (queued, running, failed, last_failure): (i64, i64, i64, Option<OffsetDateTime>) = sqlx::query_as("SELECT count(*) FILTER (WHERE state='queued'),count(*) FILTER (WHERE state='running'),count(*) FILTER (WHERE state='failed' AND updated_at>$2),max(updated_at) FILTER (WHERE state='failed' AND updated_at>$2) FROM memory_jobs WHERE binding_id=$1")
            .bind(binding).bind(now - time::Duration::hours(JOB_FAILURE_WINDOW_HOURS)).fetch_one(&mut *a.tx).await?;
        let (learning_waiting, oldest_learning, expired, missed): (i64, Option<OffsetDateTime>, i64, i64) = sqlx::query_as(&format!(
            "SELECT count(*) FILTER (WHERE state='pending'),min(created_at) FILTER (WHERE state='pending'),
                    count(*) FILTER (WHERE state='abandoned'),
                    count(*) FILTER (WHERE state='abandoned' AND kind='memory.consolidate'
                      AND NOT EXISTS (SELECT FROM memory_jobs j WHERE j.binding_id=q.binding_id AND j.kind=q.kind
                        AND j.state='succeeded' AND j.reference->'sources' @> (q.reference->'sources'))
                      AND {})
             FROM memory_learning_queue q WHERE binding_id=$1
               AND (state='pending' OR (state='abandoned' AND payload->>'abandon_reason'='expired'))",
            crate::memory::jobs::learning::CAPTURE_CONTENT_RETAINED,
        )).bind(binding).fetch_one(&mut *a.tx).await?;
        let overdue_index:i64=sqlx::query_scalar(
            "SELECT count(*) FROM memory_embedding_pending q JOIN memory_item_versions v
               ON v.binding_id=q.binding_id AND v.id=q.item_id
             WHERE q.binding_id=$1 AND v.sensitivity=ANY($2) AND q.state IN ('pending','queued','failed')
               AND q.first_pending_at<now()-interval '1 day'")
            .bind(binding).bind(&scope.sensitivities).fetch_one(&mut *a.tx).await?;
        let mut alarms: Vec<(String, OffsetDateTime)> = sqlx::query_as("SELECT code,first_seen FROM memory_quality_alarms WHERE binding_id=$1 AND active ORDER BY code LIMIT 50")
            .bind(binding).fetch_all(&mut *a.tx).await?;
        // Reconcile only the affected active alarms between scheduled sweeps.
        use crate::memory::quality::Quality;
        let enabled: bool =
            sqlx::query_scalar("SELECT enabled FROM memory_usefulness_grading WHERE singleton")
                .fetch_one(&mut *a.tx)
                .await?;
        if alarms.iter().any(|(code, _)| {
            matches!(
                code.as_str(),
                "injection_low_precision" | "retrieval_no_data"
            )
        }) {
            // Without an answer in time, the stored alarms stand.
            if let Some((low, missing)) =
                Quality::evidence_alarms_in_time(&mut a.tx, binding, now).await?
            {
                alarms.retain(|(code, _)| match code.as_str() {
                    "injection_low_precision" => low,
                    "retrieval_no_data" => missing,
                    _ => true,
                });
            }
        }
        if alarms
            .iter()
            .any(|(code, _)| code == "background_model_stalled")
            && Quality::background_status(&mut a.tx, binding).await?["stalled"] != true
        {
            alarms.retain(|(code, _)| code != "background_model_stalled");
        }
        alarms.retain(|(code, _)| match code.as_str() {
            "usefulness_judge_stalled" | "judge_latency_over_one_hour" => enabled,
            "retrieval_insufficient_cases" => false,
            _ => true,
        });
        let judging = judging::status(&mut a.tx, scope).await?;
        let corpus = corpus(&mut a.tx, scope).await?;
        let refused = refusals::current(&mut a.tx, scope.tenant_id).await?;
        a.commit().await?;

        let mut reasons = vec![];
        let mut components = Map::new();
        let at = |t: Option<OffsetDateTime>| t.map(formatted);
        if judging["status"] == "stalled" {
            reasons.push(Reason {
                code: "memory_save_judging_stalled",
                component: "save_judging",
                observed_at: None,
                message: format!("{} saved memories await judging; oldest {} seconds (target 300). Queue {} of {} ordinary slots, plus 32 reserved for saves; {} account pause(s).", judging["waiting_saves"],judging["oldest_waiting_save_seconds"],judging["queue"]["active"],judging["queue"]["ordinary_capacity"],judging["account_pauses"].as_array().map_or(0,Vec::len)),
            });
        }
        components.insert("save_judging".into(), judging);
        if let Some(first) = refused.first() {
            reasons.push(Reason {
                code: "memory_provider_refused",
                component: "providers",
                observed_at: Some(first.since),
                message: refusals::message(&refused),
            });
        }
        components.insert("providers".into(), refusals::component(&refused));

        let worker_alive =
            worker.is_some_and(|t| now - t <= time::Duration::seconds(WORKER_LIVENESS_SECONDS));
        components.insert(
            "worker".into(),
            json!({"status": if worker_alive {"healthy"} else {"offline"}, "last_seen_at": at(worker)}),
        );
        if !worker_alive {
            reasons.push(Reason {
                code: "memory_worker_offline",
                component: "worker",
                observed_at: worker,
                message: "No memory worker has reported in the last minute; learning and quality work is not running.".into(),
            });
        }

        // Recall is blocked while the binding is off, so silence is expected.
        let first_seen = [first_injection, first_activity, first_item]
            .into_iter()
            .flatten()
            .min();
        let warmed = first_seen.is_some_and(|t| now - t >= window);
        let silent = warmed && lookups == 0;
        let traffic = if fence.mode == Mode::Off {
            "disabled"
        } else if silent && activity > 0 {
            "dead"
        } else if silent {
            "stale"
        } else if lookups == 0 {
            "warming_up"
        } else {
            "healthy"
        };
        components.insert(
            "traffic".into(),
            json!({
                "status": traffic,
                "lookups_in_window":lookups,
                "injections_in_window": injections,
                "activity_in_window": activity,
                "last_injection_at": at(last_injection),
                "last_activity_at": at(last_activity),
            }),
        );
        // Monitoring off: traffic is still reported, but its silence alarm is not.
        match traffic {
            _ if !config.enabled => {}
            "dead" => reasons.push(Reason {
                code: "memory_traffic_dead",
                component: "traffic",
                observed_at: last_activity,
                message: format!("No memory lookup was recorded for {stale_after_hours} hours while {activity} captured session update(s) were recorded."),
            }),
            "stale" => reasons.push(Reason {
                code: "memory_traffic_stale",
                component: "traffic",
                observed_at: last_lookup,
                message: format!("No memory lookup was recorded for {stale_after_hours} hours."),
            }),
            _ => {}
        }

        components.insert(
            "policy".into(),
            json!({
                "status": if fence.mode == Mode::Learn && !fence.paused {"healthy"} else {"restricted"},
                "mode": fence.mode,
                "paused": fence.paused,
            }),
        );
        components.insert(
            "review_queue".into(),
            json!({
                "status": if overdue > 0 {"needs_attention"} else {"healthy"},
                "pending": pending,
                "overdue": overdue,
                "oldest_pending_at": at(oldest_pending),
                "slo_days": REVIEW_SLO_DAYS,
            }),
        );
        if overdue > 0 {
            reasons.push(Reason {
                code: "memory_review_queue_needs_attention",
                component: "review_queue",
                observed_at: oldest_pending,
                message: format!("{overdue} memory candidate(s) have waited over {REVIEW_SLO_DAYS} days for review."),
            });
        }
        components.insert(
            "pipeline".into(),
            json!({
                "status": if failed > 0 || missed > 0 {"degraded"} else {"healthy"},
                "queued_jobs": queued,
                "running_jobs": running,
                "failed_jobs_in_window": failed,
                "failure_window_hours": JOB_FAILURE_WINDOW_HOURS,
                "learning_waiting": learning_waiting,
                "learning_expired":expired,
                "expired_captures_unsaved":missed,
                "index_over_one_day":overdue_index,
                "oldest_learning_waiting_at": at(oldest_learning),
            }),
        );
        if missed > 0 {
            reasons.push(Reason {
                code: "memory_capture_expired",
                component: "pipeline",
                observed_at: None,
                message: format!("{missed} expired capture(s) have no successful consolidation."),
            });
        }
        if failed > 0 {
            reasons.push(Reason {
                code: "memory_jobs_failed",
                component: "pipeline",
                observed_at: last_failure,
                message: format!(
                    "{failed} memory job(s) failed in the last {JOB_FAILURE_WINDOW_HOURS} hours."
                ),
            });
        }
        components.insert(
            "quality".into(),
            json!({"status": if alarms.is_empty() {"healthy"} else {"degraded"}, "active_alarms": alarms.len(),"checker_enabled":enabled,"usefulness_judge":if enabled {"enabled"} else {"disabled"}}),
        );
        for (code, first) in &alarms {
            reasons.push(Reason {
                code: "memory_quality_alarm",
                component: "quality",
                observed_at: Some(*first),
                message: if code == "capture_save_needs_review" {
                    "A session part still needs saving. Inspect the failed consolidation job and its provider receipt before retrying.".into()
                } else {
                    format!("Quality alarm {code} is active.")
                },
            });
        }

        let degraded = reasons.iter().any(|r| r.component != "traffic");
        let state = match traffic {
            "dead" if config.enabled => "dead",
            _ if degraded => "degraded",
            "stale" if config.enabled => "stale",
            _ => "healthy",
        };
        let reasons: Vec<Value> = reasons
            .into_iter()
            .map(|r| {
                let mut v = json!({"code": r.code, "component": r.component, "observed_at": at(r.observed_at)});
                if include_diagnostics {
                    v["message"] = json!(r.message);
                }
                v
            })
            .collect();
        Ok(json!({
            "state": state,
            "severity": if state == "healthy" {"info"} else {"warning"},
            "enabled": config.enabled,
            "checked_at": formatted(now),
            "pending_refresh": false,
            "revision": config.revision,
            "allowed_actions": if configurable(scope) {json!(["configure"])} else {json!([])},
            "configuration": {"enabled": config.enabled, "stale_after_hours": stale_after_hours},
            "reasons": reasons,
            "components": components,
            "silence": {
                "window_hours": stale_after_hours,
                "lookups_in_window":lookups,
                "injections_in_window": injections,
                "activity_in_window": activity,
                "last_injection_at": at(last_injection),
                "last_activity_at": at(last_activity),
            },
            "alarm": {"banner_snooze_hours": config.banner_snooze_hours, "renotify_after_hours": config.renotify_after_hours},
            "corpus": corpus,
        }))
    }

    /// `PUT /api/v1/memory/health/config`: store this binding's alarm settings.
    /// `expected` is the revision the owner saw (0 before any save); a stale
    /// revision is a conflict and nothing changes.
    pub async fn configure(
        &self,
        scope: &Scope,
        fence: &Fence,
        expected: i64,
        change: AlarmChange,
    ) -> Result<Value> {
        let hours = |v: i64| (1..=MAX_HOURS).contains(&v);
        if expected < 0
            || change.expected_revision.is_some_and(|v| v != expected)
            || !hours(change.stale_after_hours)
            || change.banner_snooze_hours.is_some_and(|v| !hours(v))
            || change.renotify_after_hours.is_some_and(|v| !hours(v))
        {
            return Err(crate::memory::store::items::Error::Invalid);
        }
        if !configurable(scope) {
            return Err(crate::memory::store::items::Error::Denied);
        }
        let mut a = self
            .store
            .access(scope, fence, "memory.manage_content", true)
            .await?;
        let current = alarm_config(&mut a.tx, scope.binding_id).await?;
        if current.revision != expected {
            return Err(crate::memory::store::items::Error::Conflict);
        }
        let next = AlarmConfig {
            enabled: change.enabled,
            stale_after_hours: change.stale_after_hours,
            banner_snooze_hours: change
                .banner_snooze_hours
                .unwrap_or(current.banner_snooze_hours),
            renotify_after_hours: change
                .renotify_after_hours
                .unwrap_or(current.renotify_after_hours),
            revision: expected + 1,
        };
        let written = sqlx::query("INSERT INTO memory_health_config(binding_id,enabled,stale_after_hours,banner_snooze_hours,renotify_after_hours,revision,updated_by) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(binding_id) DO UPDATE SET enabled=excluded.enabled,stale_after_hours=excluded.stale_after_hours,banner_snooze_hours=excluded.banner_snooze_hours,renotify_after_hours=excluded.renotify_after_hours,revision=excluded.revision,updated_by=excluded.updated_by,updated_at=clock_timestamp() WHERE memory_health_config.revision=$8")
            .bind(scope.binding_id)
            .bind(next.enabled)
            .bind(next.stale_after_hours as i32)
            .bind(next.banner_snooze_hours as i32)
            .bind(next.renotify_after_hours as i32)
            .bind(next.revision)
            .bind(scope.actor_id)
            .bind(expected)
            .execute(&mut *a.tx)
            .await?;
        if written.rows_affected() != 1 {
            return Err(crate::memory::store::items::Error::Conflict);
        }
        a.commit().await?;
        Ok(json!({
            "revision": next.revision,
            "configuration": {"enabled": next.enabled, "stale_after_hours": next.stale_after_hours},
            "alarm": {"banner_snooze_hours": next.banner_snooze_hours, "renotify_after_hours": next.renotify_after_hours},
        }))
    }

    /// `GET /api/v1/memory/stats`: corpus counts and the review backlog.
    pub async fn stats(&self, scope: &Scope, fence: &Fence) -> Result<Value> {
        let mut a = self
            .store
            .access(scope, fence, "memory.inspect", false)
            .await?;
        let mut stats = corpus(&mut a.tx, scope).await?;
        let pending: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_write_candidates WHERE binding_id=$1 AND status IN ('pending','deferred')")
            .bind(scope.binding_id).fetch_one(&mut *a.tx).await?;
        let by_kind: Vec<(String, i64)> = sqlx::query_as("SELECT v.payload->>'kind',count(*) FROM memory_item_versions v WHERE v.binding_id=$1 AND v.is_latest AND v.payload IS NOT NULL AND v.status='active' AND v.sensitivity=ANY($2) GROUP BY 1 ORDER BY 1 LIMIT 50")
            .bind(scope.binding_id).bind(&scope.sensitivities).fetch_all(&mut *a.tx).await?;
        a.commit().await?;
        stats["pending_candidates"] = json!(pending);
        stats["active_by_kind"] = by_kind
            .into_iter()
            .map(|(kind, n)| (kind, json!(n)))
            .collect::<Map<_, _>>()
            .into();
        Ok(stats)
    }
}

/// Current items by status, limited to the sensitivities the grant may read.
pub(crate) async fn corpus(
    tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
    scope: &Scope,
) -> Result<Value> {
    let (active, archived, expired, pinned): (i64, i64, i64, i64) = sqlx::query_as("SELECT count(*) FILTER (WHERE v.status='active'),count(*) FILTER (WHERE v.status='archived'),count(*) FILTER (WHERE v.status='expired'),count(*) FILTER (WHERE v.status='active' AND (v.payload->>'pinned')::boolean) FROM memory_item_versions v WHERE v.binding_id=$1 AND v.is_latest AND v.payload IS NOT NULL AND v.sensitivity=ANY($2) AND NOT EXISTS(SELECT 1 FROM memory_item_versions d WHERE d.tenant_id=v.tenant_id AND d.lineage_id=v.lineage_id AND d.status='deleted')")
        .bind(scope.binding_id).bind(&scope.sensitivities).fetch_one(&mut **tx).await?;
    Ok(json!({
        "active_items": active,
        "archived_items": archived,
        "expired_items": expired,
        "pinned_items": pinned,
    }))
}
