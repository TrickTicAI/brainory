//! Account reports use only current grants for this actor, never inferred owners.
use super::*;
use crate::memory::quality::{report, Quality};

pub(super) async fn report(
    a: &Authority,
    s: &Scope,
    f: &Fence,
    daily: bool,
) -> Result<Value, Failure> {
    a.store
        .access(s, f, "memory.inspect", false)
        .await
        .map_err(failure)?
        .commit()
        .await
        .map_err(failure)?;
    let mut scopes = vec![(s.clone(), f.clone())];
    if s.actor_kind == ActorKind::Owner {
        let grants: Vec<Uuid> = sqlx::query_scalar("SELECT g.id FROM memory_facade_grants g JOIN memory_facade_bindings b ON b.id=g.binding_id WHERE b.account_id=$1 AND g.actor_id=$2 AND g.actor_kind='owner' AND g.binding_id<>$3 AND 'memory.inspect'=ANY(g.capabilities) AND g.revoked_at IS NULL AND g.expires_at>clock_timestamp() AND security_authority_current(g.security_generation) AND b.revoked_at IS NULL ORDER BY b.id,g.id")
            .bind(s.tenant_id).bind(s.actor_id).bind(s.binding_id).fetch_all(&a.pool).await.map_err(|_|Failure::unavailable())?;
        for grant in grants {
            let (scope, fence) = match a.grant_principal(grant).await {
                Ok(value) => value,
                Err(e) if e.status == StatusCode::FORBIDDEN => continue,
                Err(e) => return Err(e),
            };
            if !scopes.iter().any(|(s, _)| s.binding_id == scope.binding_id) {
                scopes.push((scope, fence));
            }
        }
    }
    let quality = Quality::new(a.store.clone());
    let cutoff = time::OffsetDateTime::now_utc();
    let mut projects = Vec::new();
    for (scope, fence) in &scopes {
        let mut row = if daily {
            quality.daily_summary_at(scope, fence, cutoff.date()).await
        } else {
            quality.report_at(scope, fence, cutoff).await
        }
        .map_err(failure)?;
        row["benchmarks"] = quality.benchmarks(scope, fence).await.map_err(failure)?;
        let mut access = a
            .store
            .access(scope, fence, "memory.inspect", false)
            .await
            .map_err(failure)?;
        if daily {
            row["active_in_last_30_days"] = json!(sqlx::query_scalar::<_, bool>(
                "SELECT memory_first_quality_activity($1,$2::timestamptz-interval '30 days',$2) IS NOT NULL"
            ).bind(scope.binding_id).bind(cutoff).fetch_one(&mut *access.tx).await.map_err(|_| Failure::unavailable())?);
        }
        row["save_judging"] = crate::memory::health::judging::status(&mut access.tx, scope)
            .await
            .map_err(failure)?;
        access.commit().await.map_err(failure)?;

        row["binding_id"] = json!(scope.binding_id);
        row["scope_type"] = json!(scope.scope_type);
        row["project"] = json!(scope.upstream_project_id);
        projects.push(row);
    }
    // Recheck every included grant/fence after assembly, not just the entry grant.
    for (scope, fence) in &scopes {
        a.store
            .access(scope, fence, "memory.inspect", false)
            .await
            .map_err(failure)?
            .commit()
            .await
            .map_err(failure)?;
    }
    // Idle projects retain their last report. Their older dates must not
    // suppress the pooled daily scores for projects still receiving updates.
    let active: Vec<_> = projects
        .iter()
        .filter(|p| p["active_in_last_30_days"] == true)
        .cloned()
        .collect();
    let reporting = if daily && !active.is_empty() {
        &active
    } else {
        &projects
    };
    let same_day = reporting
        .first()
        .and_then(|p| p["day"].as_str())
        .filter(|day| reporting.iter().all(|p| p["day"] == *day));
    let mut summary = if daily && same_day.is_none() {
        json!({"value":null,"reason":"The included projects do not yet have summaries for the same day."})
    } else {
        report::aggregate(reporting)
    };
    // Existing scorecard clients render reasons, so judging delays are visible
    // without requiring a coordinated frontend upgrade.
    let waiting: i64 = projects
        .iter()
        .filter_map(|p| p["save_judging"]["waiting_saves"].as_i64())
        .sum();
    let age = projects
        .iter()
        .filter_map(|p| p["save_judging"]["oldest_waiting_save_seconds"].as_i64())
        .max()
        .unwrap_or(0);
    let mut pauses = Vec::new();
    for p in &projects {
        if let Some(accounts) = p["save_judging"]["account_pauses"].as_array() {
            for account in accounts {
                if !pauses.contains(account) {
                    pauses.push(account.clone());
                }
            }
        }
    }
    let queue = projects
        .first()
        .map(|p| p["save_judging"]["queue"].clone())
        .unwrap_or(Value::Null);
    summary["save_judging"] = json!({"waiting_saves":waiting,"oldest_waiting_save_seconds":age,"slo_seconds":crate::memory::health::judging::SAVE_SLO_SECONDS,"queue":queue,"account_pauses":pauses});
    if waiting > 0 || queue["full"] == true || !pauses.is_empty() {
        if !summary["reasons"].is_array() {
            summary["reasons"] = json!([]);
        }
        summary["reasons"].as_array_mut().unwrap().push(json!(format!(
            "Save judging: {waiting} waiting; oldest {age} seconds (target 300). Queue {} of {} ordinary slots, plus 32 reserved for saves; {} account pause(s).",
            queue["active"],queue["ordinary_capacity"],pauses.len()
        )));
    }
    Ok(
        json!({"contract_version":report::VERSION,"definitions_version":super::super::quality::scorecard::DEFINITIONS_VERSION,"target":9,"scale":10,"generated_at":crate::memory::store::items::formatted(time::OffsetDateTime::now_utc()),"day":same_day,"partial":!daily,"aggregation":"pooled_counts_projects_where_enough","trend_method":"point_change_from_exact_earlier_utc_day","scope":"all_inspectable_projects_for_actor","summary":summary,"projects":projects}),
    )
}

/// CLI owner credentials stay out of the agent facade. The ADE uses dispatch.
pub(super) async fn owner_report(
    State(a): State<Authority>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
) -> Result<Json<Value>, Failure> {
    if uri.query().is_some() {
        return Err(Failure::invalid());
    }
    let principal = a.principal(&headers, true).await?;
    let value = report(
        &a,
        &principal.scope,
        &principal.fence,
        uri.path().ends_with("daily-summary"),
    )
    .await?;
    let current = a.principal(&headers, true).await?;
    if !current.same_credential(&principal)
        || current.scope != principal.scope
        || current.fence != principal.fence
    {
        return Err(Failure::changed());
    }
    Ok(Json(value))
}

/// Independent numeric snapshots: no quality tick, provider call or stored stale
/// fence. Lease each due binding and re-admit its current owner grant.
pub(in crate::memory) async fn snapshot_due(
    context: &crate::memory::runtime_authority::RuntimeAuthority,
) -> crate::memory::store::items::Result<usize> {
    snapshot_due_at(context, time::OffsetDateTime::now_utc()).await
}

pub(in crate::memory) async fn snapshot_due_at(
    context: &crate::memory::runtime_authority::RuntimeAuthority,
    now: time::OffsetDateTime,
) -> crate::memory::store::items::Result<usize> {
    use crate::memory::store::items::Error;
    if !context.enabled() {
        return Err(Error::Unavailable);
    }
    let pool = context.pool();
    let rows: Vec<(Uuid, time::Date, i64)> =
        sqlx::query_as(include_str!("../quality/claim_daily.sql"))
            .bind(context.fixture())
            .bind(now)
            .fetch_all(pool)
            .await?;
    let count = rows.len();
    let authority = Authority::with_context(context.clone());
    let quality = Quality::new(context.store());
    for (binding, day, generation) in rows {
        let grants: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM memory_facade_grants WHERE binding_id=$1 AND actor_kind='owner' AND NOT read_only AND 'memory.manage_content'=ANY(capabilities) AND 'memory.inspect'=ANY(capabilities) AND revoked_at IS NULL AND expires_at>clock_timestamp() AND security_authority_current(security_generation) ORDER BY expires_at DESC,id")
            .bind(binding).fetch_all(pool).await?;
        let end = (day + time::Duration::days(1))
            .with_time(time::Time::MIDNIGHT)
            .assume_utc();
        let mut completed = false;
        for grant in grants {
            let Ok((scope, fence)) = authority.grant_principal(grant).await else {
                continue;
            };
            // Compute causal aggregates first so the immutable score includes them.
            if quality.causal_ab_day(&scope, &fence, end).await.is_ok()
                && quality.snapshot_day(&scope, &fence, end).await.is_ok()
            {
                completed = true;
                break;
            }
        }
        sqlx::query("UPDATE memory_scorecard_schedule SET day=CASE WHEN $3 THEN $4::date+1 ELSE day END,next_at=CASE WHEN $3 THEN greatest($5,($4::date+2)::timestamp AT TIME ZONE 'UTC') ELSE $5+interval '5 minutes' END,last_state=CASE WHEN $3 THEN 'completed' ELSE 'blocked_policy_or_unavailable' END WHERE binding_id=$1 AND generation=$2")
            .bind(binding).bind(generation).bind(completed).bind(day).bind(now).execute(pool).await?;
    }
    Ok(count)
}

/// Persist numeric alarms independently of the daily replay/tuning schedule.
/// Resolve a current owner grant on every sweep; a stale stored schedule fence
/// cannot leave an outage invisible. No provider calls or authority mutation.
pub(in crate::memory) async fn alarms_due_at(
    context: &crate::memory::runtime_authority::RuntimeAuthority,
    now: time::OffsetDateTime,
) -> crate::memory::store::items::Result<usize> {
    use crate::memory::store::items::Error;
    if !context.enabled() {
        return Err(Error::Unavailable);
    }
    let pool = context.pool();
    let rows: Vec<(Uuid, i64)> = sqlx::query_as(
        "UPDATE memory_scorecard_schedule q SET alarms_generation=alarms_generation+1,alarms_next_at=$2::timestamptz+interval '5 minutes',alarms_last_state='running' WHERE binding_id IN (SELECT pending.binding_id FROM memory_scorecard_schedule pending JOIN memory_item_store_state state ON state.binding_id=pending.binding_id JOIN memory_facade_bindings b ON b.id=pending.binding_id WHERE state.fixture_only=$1 AND state.restore_ready AND b.revoked_at IS NULL AND pending.alarms_next_at<=$2 ORDER BY pending.alarms_next_at,pending.binding_id LIMIT 64 FOR UPDATE OF pending SKIP LOCKED) RETURNING binding_id,alarms_generation")
        .bind(context.fixture()).bind(now).fetch_all(pool).await?;
    let count = rows.len();
    let authority = Authority::with_context(context.clone());
    let quality = Quality::new(context.store());
    for (binding, generation) in rows {
        let grants: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM memory_facade_grants WHERE binding_id=$1 AND actor_kind='owner' AND NOT read_only AND 'memory.manage_content'=ANY(capabilities) AND 'memory.inspect'=ANY(capabilities) AND revoked_at IS NULL AND expires_at>clock_timestamp() AND security_authority_current(security_generation) ORDER BY expires_at DESC,id")
            .bind(binding).fetch_all(pool).await?;
        let (mut admitted, mut completed) = (false, false);
        for grant in grants {
            let Ok((scope, fence)) = authority.grant_principal(grant).await else {
                continue;
            };
            if let Ok(all) = quality.refresh_alarms(&scope, &fence, now).await {
                admitted = true;
                // A rule that did not finish is asked again on the next sweep.
                completed = all;
                break;
            }
        }
        if !admitted {
            // Leave the grant failure visible and retry on the blocked cadence.
            if Quality::clear_resolved(context, binding, now)
                .await
                .is_err()
            {
                tracing::warn!("could not reconcile blocked binding alarms");
            }
        }
        sqlx::query("UPDATE memory_scorecard_schedule SET alarms_next_at=$4::timestamptz+CASE WHEN $3 THEN interval '1 hour' ELSE interval '5 minutes' END,alarms_last_state=CASE WHEN $3 THEN 'completed' ELSE 'blocked_policy_or_unavailable' END WHERE binding_id=$1 AND alarms_generation=$2")
            .bind(binding).bind(generation).bind(completed).bind(now).execute(pool).await?;
    }
    Ok(count)
}
