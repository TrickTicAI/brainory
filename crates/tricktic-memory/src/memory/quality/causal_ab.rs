//! Project-randomized hook holdout. Only numeric effort reaches this producer.
use super::*;
use memory_protocol::memory::ActorKind;
use rand::Rng;
pub(in crate::memory) mod policy;

/// EX-95 outcome report body. `task_kind` is accepted for clients that send
/// it, but the stored row needs only the key: kinds come from session tasks.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outcome {
    pub task_key: Uuid,
    pub kind: String,
    pub value: String,
    pub source: String,
    #[serde(default)]
    pub session_id: Option<Uuid>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub observed_at: Option<OffsetDateTime>,
    #[serde(default)]
    pub task_kind: Option<String>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

impl Quality {
    pub async fn causal_ab_settings(
        &self,
        s: &Scope,
        f: &Fence,
        update: Option<(bool, f64)>,
    ) -> Result<Value> {
        self.causal_ab_configuration(s, f, update, false).await
    }

    pub async fn causal_ab_configuration(
        &self,
        s: &Scope,
        f: &Fence,
        update: Option<(bool, f64)>,
        account_default: bool,
    ) -> Result<Value> {
        if update.is_some() && !account_default && s.scope_type != "project" {
            return Err(Error::Invalid);
        }
        if s.actor_kind != ActorKind::Owner {
            return Err(Error::Denied);
        }
        let mut a = self
            .retrieval
            .store
            .access(
                s,
                f,
                if update.is_some() {
                    "memory.manage_content"
                } else {
                    "memory.inspect"
                },
                update.is_some(),
            )
            .await?;
        if let Some((enabled, share)) = update {
            if !share.is_finite() || !(0.01..=0.5).contains(&share) {
                return Err(Error::Invalid);
            }
            if !account_default {
                policy::archive(&mut a).await?;
            }
            if account_default {
                sqlx::query("INSERT INTO memory_account_causal_ab_defaults(account_id,enabled,holdout_share) VALUES($1,$2,$3) ON CONFLICT(account_id) DO UPDATE SET enabled=excluded.enabled,holdout_share=excluded.holdout_share,revision=memory_account_causal_ab_defaults.revision+CASE WHEN (memory_account_causal_ab_defaults.enabled,memory_account_causal_ab_defaults.holdout_share) IS DISTINCT FROM (excluded.enabled,excluded.holdout_share) THEN 1 ELSE 0 END")
                    .bind(s.tenant_id).bind(enabled).bind(share).execute(&mut *a.tx).await?;
            } else {
                sqlx::query("INSERT INTO memory_causal_ab_settings(binding_id,enabled,holdout_share,scope,fence,last_state) VALUES($1,$2,$3,$4,$5,CASE WHEN $2 THEN 'pending' ELSE 'disabled' END) ON CONFLICT(binding_id) DO UPDATE SET enabled=excluded.enabled,holdout_share=excluded.holdout_share,scope=excluded.scope,fence=excluded.fence,generation=memory_causal_ab_settings.generation+1,next_at=clock_timestamp(),last_state=excluded.last_state,revision=memory_causal_ab_settings.revision+CASE WHEN (memory_causal_ab_settings.enabled,memory_causal_ab_settings.holdout_share) IS DISTINCT FROM (excluded.enabled,excluded.holdout_share) THEN 1 ELSE 0 END")
                .bind(s.binding_id).bind(enabled).bind(share).bind(json!(s)).bind(json!(f)).execute(&mut *a.tx).await?;
            }
        }
        let defaults: Option<(bool,f64,i64)> = sqlx::query_as("SELECT enabled,holdout_share,revision FROM memory_account_causal_ab_defaults WHERE account_id=$1").bind(s.tenant_id).fetch_optional(&mut *a.tx).await?;
        let (default_enabled, default_share, default_revision) =
            defaults.unwrap_or((false, 0.1, 0));
        let row: Option<(bool,f64,i64)> = sqlx::query_as("SELECT enabled,holdout_share,revision FROM memory_causal_ab_settings WHERE binding_id=$1").bind(s.binding_id).fetch_optional(&mut *a.tx).await?;
        let (enabled, share, revision) = row.unwrap_or((false, 0.1, 0));
        let version = policy::version(&mut a).await?;
        a.commit().await?;
        Ok(
            json!({"policy_version":version,"contract_version":"memory.causal-ab/v1","enabled":enabled,"holdout_share":share,"revision":revision,"account_default":{"enabled":default_enabled,"holdout_share":default_share,"revision":default_revision}}),
        )
    }

    /// Used by hooks before *any* automatic memory (including global/context).
    pub async fn causal_ab_session(&self, s: &Scope, f: &Fence, session: Uuid) -> Result<Value> {
        let mut a = self.retrieval.store.access(s, f, "recall", false).await?;
        if a.effective_mode() == memory_protocol::memory::Mode::Off {
            return Err(Error::Denied);
        }
        let holdout = suppress(&mut a, Some(session)).await?;
        let version = policy::version(&mut a).await?;
        let standing_allowed = !holdout || policy::standing_allowed(&mut a, Some(session)).await?;
        a.commit().await?;
        Ok(
            json!({"contract_version":"memory.causal-ab/v1","holdout":holdout, "policy_version":version,"standing_allowed":standing_allowed}),
        )
    }

    /// EX-95: a content-free task outcome (CI, board, owner or client). The
    /// task key is the client's hash; nothing else identifies the task. Agents
    /// may report `client` and `ci` outcomes; `owner` and `board` need the owner.
    /// Disabled experiments store nothing. Same key and request replay; a
    /// different request under a used key conflicts.
    pub async fn causal_ab_outcome(
        &self,
        s: &Scope,
        f: &Fence,
        outcome: &Outcome,
        key: &str,
    ) -> Result<Value> {
        if s.scope_type != "project"
            || key.is_empty()
            || key.len() > 128
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
            || !["correctness", "completion", "rework"].contains(&outcome.kind.as_str())
            || !["pass", "fail", "unknown"].contains(&outcome.value.as_str())
            || !["ci", "board", "owner", "client"].contains(&outcome.source.as_str())
            || outcome
                .task_kind
                .as_deref()
                .is_some_and(|k| !["board_unit", "task", "branch"].contains(&k))
        {
            return Err(Error::Invalid);
        }
        if matches!(outcome.source.as_str(), "owner" | "board") && s.actor_kind != ActorKind::Owner
        {
            return Err(Error::Denied);
        }
        let now = OffsetDateTime::now_utc();
        let observed = outcome.observed_at.unwrap_or(now);
        if observed > now + time::Duration::minutes(5) || observed < now - time::Duration::days(400)
        {
            return Err(Error::Invalid);
        }
        let mut a = self.retrieval.store.access(s, f, "remember", true).await?;
        if a.effective_mode() == memory_protocol::memory::Mode::Off {
            return Err(Error::Denied);
        }
        let enabled: bool = sqlx::query_scalar(
            "SELECT coalesce((SELECT enabled FROM memory_causal_ab_settings WHERE binding_id=$1),false)",
        )
        .bind(s.binding_id)
        .fetch_one(&mut *a.tx)
        .await?;
        if !enabled {
            a.commit().await?;
            return Ok(
                json!({"contract_version":outcomes::CONTRACT,"accepted":false,"reason":"experiment_disabled"}),
            );
        }
        if let Some(session) = outcome.session_id {
            // Agents attach outcomes only to their own assigned sessions.
            let known: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_causal_ab_sessions WHERE binding_id=$1 AND session_id=$2 AND (actor_id=$3 OR $4))")
                .bind(s.binding_id).bind(session).bind(s.actor_id).bind(s.actor_kind == ActorKind::Owner).fetch_one(&mut *a.tx).await?;
            if !known {
                return Err(Error::Invalid);
            }
        }
        use sha2::Digest;
        let digest = hex::encode(sha2::Sha256::digest(serde_json::to_vec(&json!([
            outcome.task_key,
            outcome.kind,
            outcome.value,
            outcome.source,
            outcome.session_id,
            outcome
                .observed_at
                .map(|t| t.unix_timestamp_nanos().to_string())
        ]))?));
        let id: Option<Uuid> = sqlx::query_scalar("INSERT INTO memory_causal_ab_outcomes(id,binding_id,actor_id,session_id,task_key,kind,value,source,idempotency_key,request_digest,observed_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) ON CONFLICT(binding_id,idempotency_key) DO NOTHING RETURNING id")
            .bind(Uuid::new_v4()).bind(s.binding_id).bind(s.actor_id).bind(outcome.session_id).bind(outcome.task_key).bind(&outcome.kind).bind(&outcome.value).bind(&outcome.source).bind(key).bind(&digest).bind(observed).fetch_optional(&mut *a.tx).await?;
        let (id, replayed) = match id {
            Some(id) => (id, false),
            None => {
                let (id, saved): (Uuid, String) = sqlx::query_as("SELECT id,request_digest FROM memory_causal_ab_outcomes WHERE binding_id=$1 AND idempotency_key=$2")
                    .bind(s.binding_id).bind(key).fetch_one(&mut *a.tx).await?;
                if saved != digest {
                    return Err(Error::Conflict);
                }
                (id, true)
            }
        };
        a.commit().await?;
        Ok(
            json!({"contract_version":outcomes::CONTRACT,"accepted":true,"id":id,"replayed":replayed}),
        )
    }

    /// One rolling 30-day snapshot per UTC day, under the schedule's current grant.
    pub async fn causal_ab_day(&self, s: &Scope, f: &Fence, end: OffsetDateTime) -> Result<Value> {
        let mut a = self
            .retrieval
            .store
            .access(s, f, "memory.manage_content", true)
            .await?;
        let settings: Option<(bool, i64)> = sqlx::query_as(
            "SELECT enabled,revision FROM memory_causal_ab_settings WHERE binding_id=$1",
        )
        .bind(s.binding_id)
        .fetch_optional(&mut *a.tx)
        .await?;
        let (enabled, revision) = settings.unwrap_or((false, 0));
        // Old/unassigned/erased/internal/excluded sessions never become controls.
        // Cumulative client reports use max; explicit span reports are summed.
        type Cohort = (
            bool,
            Option<f64>,
            Option<f64>,
            Uuid,
            f64,
            Option<Uuid>,
            Option<String>,
            i64,
        );
        let cohort: Vec<Cohort> = sqlx::query_as(include_str!("causal_ab.sql"))
            .bind(s.binding_id)
            .bind(revision)
            .bind(end - time::Duration::days(30))
            .bind(end)
            .fetch_all(&mut *a.tx)
            .await?;
        let rows: Vec<(bool, Option<f64>, Option<f64>)> =
            cohort.iter().map(|r| (r.0, r.1, r.2)).collect();
        let mut report = statistics(&rows);
        if !enabled || rows.len() > 10000 {
            report = statistics(&[]);
            report["reason"] = json!(if !enabled {
                "Experiment is disabled."
            } else {
                "Cohort exceeds the bounded sample limit."
            });
        }
        let (lookups, nonempty): (i64, i64) = sqlx::query_as(include_str!("causal_injection.sql"))
            .bind(s.binding_id)
            .bind(revision)
            .bind(end - time::Duration::days(30))
            .bind(end)
            .fetch_one(&mut *a.tx)
            .await?;
        let mut health = automatic::metrics(lookups as u64, nonempty as u64);
        health.as_object_mut().unwrap().remove("window_hours");
        health["window_days"] = json!(30);
        health["cohort_truncated"] = json!(rows.len() > 10000);
        report["injection_health"] = health;
        if enabled && rows.len() <= 10000 && report["injection_health"]["near_empty"] == true {
            report["observed_conclusion"] = report["conclusion"].clone();
            report["conclusion"] = json!("near_empty_injection");
            report["status"] = json!("insufficient_data");
            report["reason"] = json!("The memory arm received memory in fewer than 10% of at least 20 hook lookups; this comparison cannot establish the effect of useful memory.");
            report["summary"] = report["reason"].clone();
            report["confidence"] = json!("insufficient");
        }
        // EX-95: task outcomes and task-clustered effort, beside the
        // unchanged session-level fields the scorecard reads.
        let sessions: Vec<outcomes::Session> = if enabled && rows.len() <= 10000 {
            cohort
                .into_iter()
                .map(|r| outcomes::Session {
                    holdout: r.0,
                    tokens: r.1,
                    exploration: r.2,
                    session: r.3,
                    assigned: r.4,
                    task: r.5.zip(r.6),
                    task_count: r.7,
                })
                .collect()
        } else {
            Vec::new()
        };
        let mut keys: Vec<Uuid> = sessions
            .iter()
            .filter_map(|s| s.task.as_ref().map(|t| t.0))
            .collect();
        keys.sort();
        keys.dedup();
        let reports: Vec<(Uuid, String, String, f64)> = sqlx::query_as("SELECT task_key,kind,value,extract(epoch FROM observed_at)::float8 FROM memory_causal_ab_outcomes WHERE binding_id=$1 AND task_key=ANY($2) AND recorded_at<$3 AND observed_at<$3 ORDER BY observed_at,recorded_at,id LIMIT 100000")
            .bind(s.binding_id).bind(&keys).bind(end).fetch_all(&mut *a.tx).await?;
        let later: Vec<(Uuid, f64)> = sqlx::query_as("SELECT task_key,extract(epoch FROM first_seen)::float8 FROM memory_causal_ab_tasks WHERE binding_id=$1 AND task_key=ANY($2) AND first_seen<$3 LIMIT 100000")
            .bind(s.binding_id).bind(&keys).bind(end).fetch_all(&mut *a.tx).await?;
        let reports: Vec<outcomes::Report> = reports
            .into_iter()
            .map(|(task, kind, value, observed)| outcomes::Report {
                task,
                kind,
                value,
                observed,
            })
            .collect();
        report["outcomes"] = outcomes::report(
            &sessions,
            &reports,
            &later,
            end.unix_timestamp() as f64,
            report["conclusion"].as_str().unwrap_or("insufficient_data"),
        );
        let version = policy::version(&mut a).await?;
        report["policy_version"] = json!(version);
        report["estimand"] = json!(policy::estimand(&version));
        report["enabled"] = json!(enabled);
        report["experiment_revision"] = json!(revision);
        report["window_days"] = json!(30);
        report["window_end"] = json!(end.to_string());
        report["window_end_unix"] = json!(end.unix_timestamp());
        sqlx::query("INSERT INTO memory_quality_runs(id,binding_id,kind,day,state,report) VALUES($1,$2,'causal_ab',$3,$4,$5) ON CONFLICT(binding_id,kind,day) DO UPDATE SET state=excluded.state,report=excluded.report")
            .bind(Uuid::new_v4()).bind(s.binding_id).bind(end.date()).bind(report["status"].as_str().unwrap_or("insufficient_data")).bind(&report).execute(&mut *a.tx).await?;
        a.commit().await?;
        Ok(report)
    }

    /// Separate daily numeric job: enabling an experiment does not enable the
    /// general quality schedule, providers, learning jobs or model calls.
    pub(super) async fn run_causal_ab_due(
        context: &crate::memory::runtime_authority::RuntimeAuthority,
    ) -> Result<usize> {
        let pool = context.pool();
        let rows:Vec<(Uuid,Value,Value,i64)>=sqlx::query_as("UPDATE memory_causal_ab_settings q SET generation=generation+1,next_at=clock_timestamp()+interval '5 minutes',last_state='running' WHERE binding_id IN (SELECT pending.binding_id FROM memory_causal_ab_settings pending JOIN memory_item_store_state state ON state.binding_id=pending.binding_id WHERE state.fixture_only=$1 AND state.restore_ready AND pending.enabled AND pending.scope IS NOT NULL AND pending.fence IS NOT NULL AND pending.next_at<=clock_timestamp() AND memory_first_quality_activity(pending.binding_id,now()-interval '30 days',now()) IS NOT NULL ORDER BY pending.next_at,pending.binding_id LIMIT 4 FOR UPDATE OF pending SKIP LOCKED) RETURNING binding_id,scope,fence,generation")
            .bind(context.fixture()).fetch_all(pool).await?;
        let count = rows.len();
        let midnight = OffsetDateTime::now_utc()
            .date()
            .with_time(time::Time::MIDNIGHT)
            .assume_utc();
        for (binding, scope, fence, generation) in rows {
            let s: Scope = serde_json::from_value(scope)?;
            let f: Fence = serde_json::from_value(fence)?;
            let result = Self::new(context.store())
                .causal_ab_day(&s, &f, midnight)
                .await;
            sqlx::query("UPDATE memory_causal_ab_settings SET next_at=clock_timestamp()+interval '1 day',last_state=$2 WHERE binding_id=$1 AND generation=$3")
                .bind(binding).bind(if result.is_ok() {"completed"} else {"blocked_policy_or_unavailable"}).bind(generation).execute(pool).await?;
        }
        Ok(count)
    }
}

/// Runs before providers and cache delivery. Assignment is durable even while
/// disabled, so enabling the setting never randomizes an existing hooked session.
pub(in crate::memory) async fn suppress(a: &mut Access, session: Option<Uuid>) -> Result<bool> {
    if a.scope.scope_type != "project" {
        return Ok(false);
    }
    let setting: Option<(bool, f64, i64)> = sqlx::query_as(
        "SELECT enabled,holdout_share,revision FROM memory_causal_ab_settings WHERE binding_id=$1",
    )
    .bind(a.scope.binding_id)
    .fetch_optional(&mut *a.tx)
    .await?;
    let (enabled, share, revision) = setting.unwrap_or((false, 0.1, 0));
    let Some(session) = session else {
        return Ok(enabled);
    }; // Unidentified hooks cannot escape a live holdout.
    let prior: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_retrieval_receipts WHERE binding_id=$1 AND actor_id=$2 AND session_id=$3) OR EXISTS(SELECT 1 FROM memory_capture_sources WHERE binding_id=$1 AND actor_id=$2 AND session_id=$3 AND (erased OR internal OR excluded OR last_seen IS NOT NULL))")
        .bind(a.scope.binding_id).bind(a.scope.actor_id).bind(session).fetch_one(&mut *a.tx).await?;
    let version = policy::version(a).await?;
    let holdout = draw(share, rand::thread_rng().gen::<f64>());
    sqlx::query("INSERT INTO memory_causal_ab_sessions(binding_id,actor_id,session_id,revision,enrolled,holdout,policy_version) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT DO NOTHING")
        .bind(a.scope.binding_id).bind(a.scope.actor_id).bind(session).bind(revision).bind(enabled && !prior).bind(holdout).bind(version).execute(&mut *a.tx).await?;
    let withheld: bool = sqlx::query_scalar("SELECT enrolled AND holdout AND revision=$4 FROM memory_causal_ab_sessions WHERE binding_id=$1 AND actor_id=$2 AND session_id=$3")
        .bind(a.scope.binding_id).bind(a.scope.actor_id).bind(session).bind(revision).fetch_one(&mut *a.tx).await?;
    Ok(enabled && withheld)
}
fn draw(share: f64, uniform: f64) -> bool {
    uniform < share
}

/// Admitted capture supplies only allowlisted counters. No prompt, tool
/// arguments, file names, summaries, or memory text enter this table.
pub(in crate::memory) async fn effort(
    a: &mut Access,
    session: Uuid,
    h: &memory_protocol::memory::capture::Handoff,
) -> Result<()> {
    // EX-95: a content-free task identity clusters correlated sessions. The
    // client hashes the board unit, task or branch into a UUID-shaped key;
    // the raw identifier never leaves the client. Bounded per session.
    let task_key = h.effort["task_key"]
        .as_str()
        .filter(|k| k.len() == 36)
        .and_then(|k| Uuid::parse_str(k).ok());
    let task_kind = h.effort["task_kind"]
        .as_str()
        .filter(|k| matches!(*k, "board_unit" | "task" | "branch"));
    if let Some((key, kind)) = task_key.zip(task_kind) {
        sqlx::query("INSERT INTO memory_causal_ab_tasks(binding_id,actor_id,session_id,task_key,task_kind) SELECT $1,$2,$3,$4,$5 WHERE EXISTS(SELECT 1 FROM memory_causal_ab_sessions WHERE binding_id=$1 AND actor_id=$2 AND session_id=$3 AND enrolled) AND (SELECT count(*) FROM memory_causal_ab_tasks WHERE binding_id=$1 AND actor_id=$2 AND session_id=$3) < 16 ON CONFLICT(binding_id,actor_id,session_id,task_key) DO UPDATE SET last_seen=clock_timestamp()")
            .bind(a.scope.binding_id).bind(a.scope.actor_id).bind(session).bind(key).bind(kind).execute(&mut *a.tx).await?;
    }
    if h.effort["complete"] == false {
        sqlx::query("UPDATE memory_causal_ab_sessions SET telemetry_complete=false WHERE binding_id=$1 AND actor_id=$2 AND session_id=$3")
            .bind(a.scope.binding_id).bind(a.scope.actor_id).bind(session).execute(&mut *a.tx).await?;
    }
    if !h.effort["complete"].is_boolean() {
        return Ok(());
    }
    let cumulative = match h.effort["measurement"].as_str() {
        Some("cumulative") => true,
        Some("span") => false,
        _ => return Ok(()),
    };
    let count = |v: &Value| v.as_i64().filter(|n| (0..=1_000_000_000_000).contains(n));
    let tokens = count(&h.usage["usage_total"]);
    let exploration = count(&h.effort["explore_calls"]);
    sqlx::query("INSERT INTO memory_causal_ab_effort(binding_id,actor_id,session_id,source_id,generation,start_offset,end_offset,cumulative,tokens,exploration,finished_at) SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9,$10,CASE WHEN $11 THEN clock_timestamp() END WHERE EXISTS(SELECT 1 FROM memory_causal_ab_sessions WHERE binding_id=$1 AND actor_id=$2 AND session_id=$3 AND enrolled) ON CONFLICT(source_id,generation,start_offset,end_offset) DO UPDATE SET finished_at=CASE WHEN $11 THEN clock_timestamp() ELSE NULL END,reported_at=clock_timestamp()")
        .bind(a.scope.binding_id).bind(a.scope.actor_id).bind(session).bind(h.source_id).bind(h.generation).bind(h.start).bind(h.end).bind(cumulative).bind(tokens).bind(exploration).bind(h.phase=="final").execute(&mut *a.tx).await?;
    Ok(())
}

mod outcomes;
mod stats;
use stats::statistics;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn random_assignment_uses_configurable_uniform_share() {
        for share in [0.01, 0.1, 0.5] {
            let held = (0..10000)
                .filter(|n| draw(share, (*n as f64 + 0.5) / 10000.0))
                .count();
            assert_eq!(held, (share * 10000.0) as usize);
        }
        assert!(draw(0.1, 0.09999));
        assert!(!draw(0.1, 0.1));
    }
}
