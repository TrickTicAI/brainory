//! Overview, usage per role and day, and the change history.
use super::*;

/// Calls of one model on one surface and UTC day.
pub(super) struct UsageGroup {
    pub day: String,
    pub surface: String,
    /// Billed by a flat subscription: no metered cost.
    pub flat: bool,
    pub calls: i64,
    pub failed: i64,
    pub microusd: i64,
    pub unknown: i64,
}
type Grouped = (String, String, Option<Value>, i64, i64, i64, i64);
type Change = (
    i64,
    String,
    String,
    String,
    Value,
    Uuid,
    String,
    time::OffsetDateTime,
);
/// The recorded failure (EX-19 vocabulary) as one plain sentence.
pub(super) fn sentence(failure: Option<&Value>) -> String {
    let Some(failure) = failure else {
        return "The last call failed and the provider gave no reason.".into();
    };
    if failure["class"] == "timeout" {
        return match failure["limit_ms"].as_u64() {
            Some(ms) => format!("The provider did not answer within the {ms} ms limit."),
            None => "The provider did not answer in time.".into(),
        };
    }
    let cause = match failure["class"].as_str().unwrap_or("unknown") {
        "credentials" => "The provider refused the account key; replace the key for this account",
        "quota" => "The account reached its usage or rate limit",
        "unavailable" => "The provider was unavailable",
        "invalid_output" => "The model did not answer in the required format",
        "rejected" => "The provider rejected the request as sent",
        _ => "The last call ended without a clear result and may have been billed",
    };
    match failure["api_status"].as_u64() {
        Some(status) => format!("{cause} (HTTP {status})."),
        None => format!("{cause}."),
    }
}

impl Providers {
    /// Usage of the whole account for the last `days` UTC days, today included.
    pub(super) async fn usage_groups(&self, a: &mut Access, days: i64) -> Result<Vec<UsageGroup>> {
        let rows: Vec<Grouped> = sqlx::query_as("SELECT to_char(date_trunc('day',created_at,'UTC') AT TIME ZONE 'UTC','YYYY-MM-DD'),surface,(array_agg(assignment))[1],count(*) FILTER (WHERE attempts>0),count(*) FILTER (WHERE state='failed'),coalesce(sum((cost->>'microusd')::bigint) FILTER (WHERE cost->>'source' IN ('observed','estimated')),0)::bigint,count(*) FILTER (WHERE attempts>0 AND cost->>'source'='unknown') FROM memory_provider_usage WHERE tenant_id=$1 AND created_at>=date_trunc('day',now(),'UTC')-make_interval(days=>$2::int) GROUP BY 1,2,assignment->>'provider',assignment->>'model' ORDER BY 1 DESC,2")
            .bind(a.scope.tenant_id).bind((days - 1) as i32).fetch_all(&mut *a.tx).await?;
        Ok(rows
            .into_iter()
            .map(|(day, surface, sample, calls, failed, microusd, unknown)| {
                let flat = sample
                    .and_then(|v| serde_json::from_value::<Model>(v).ok())
                    .is_some_and(|m| {
                        self.adapters
                            .get(&m.provider)
                            .is_some_and(|adapter| adapter.flat_rate(&m))
                    });
                UsageGroup {
                    day,
                    surface,
                    flat,
                    calls,
                    failed,
                    microusd,
                    unknown,
                }
            })
            .collect())
    }

    pub(super) async fn usage(&self, a: &mut Access, days: i64) -> Result<api::Usage> {
        let mut rows: BTreeMap<(std::cmp::Reverse<String>, String), api::UsageRow> =
            BTreeMap::new();
        for g in self.usage_groups(a, days).await? {
            let role = Surface::ALL
                .into_iter()
                .find(|s| s.key() == g.surface)
                .and_then(Role::of)
                .map_or("other", Role::key);
            let row = rows
                .entry((std::cmp::Reverse(g.day.clone()), role.to_owned()))
                .or_insert_with(|| api::UsageRow {
                    day: g.day.clone(),
                    role: role.into(),
                    calls: 0,
                    failed: 0,
                    concurrency_refusals: 0,
                    hourly_refusals: 0,
                    spend_refusals: 0,
                    metered_microusd: 0,
                    flat_rate_calls: 0,
                    unknown_cost_calls: 0,
                });
            row.calls += g.calls;
            row.failed += g.failed;
            if g.flat {
                row.flat_rate_calls += g.calls;
            } else {
                row.metered_microusd += g.microusd;
                row.unknown_cost_calls += g.unknown;
            }
        }
        let refusals: Vec<(String, String, String, i64)> = sqlx::query_as("SELECT day::text,surface,reason,sum(refusals)::bigint FROM memory_provider_limit_refusals WHERE tenant_id=$1 AND day>=(now() AT TIME ZONE 'UTC')::date-($2::int-1) GROUP BY day,surface,reason")
            .bind(a.scope.tenant_id).bind(days as i32).fetch_all(&mut *a.tx).await?;
        for (day, surface, reason, count) in refusals {
            let role = Surface::ALL
                .into_iter()
                .find(|s| s.key() == surface)
                .and_then(Role::of)
                .map_or("other", Role::key);
            let row = rows
                .entry((std::cmp::Reverse(day.clone()), role.into()))
                .or_insert_with(|| api::UsageRow {
                    day,
                    role: role.into(),
                    calls: 0,
                    failed: 0,
                    concurrency_refusals: 0,
                    hourly_refusals: 0,
                    spend_refusals: 0,
                    metered_microusd: 0,
                    flat_rate_calls: 0,
                    unknown_cost_calls: 0,
                });
            match reason.as_str() {
                "concurrency" => row.concurrency_refusals += count,
                "hourly" => row.hourly_refusals += count,
                "spend" => row.spend_refusals += count,
                _ => return Err(Error::Unavailable),
            }
        }
        Ok(api::Usage {
            contract: CONTRACT.into(),
            days,
            time_zone: "UTC".into(),
            rows: rows.into_values().collect(),
        })
    }

    pub(super) async fn history(&self, a: &mut Access, after: Option<i64>) -> Result<api::History> {
        let rows: Vec<Change> = sqlx::query_as("SELECT id,kind,subject,action,detail,actor_id,actor_kind,changed_at FROM memory_account_settings_history WHERE account_id=$1 AND ($2::bigint IS NULL OR id<$2) ORDER BY id DESC LIMIT 101")
            .bind(a.scope.tenant_id).bind(after).fetch_all(&mut *a.tx).await?;
        let partial = rows.len() > 100;
        let items: Vec<api::HistoryEntry> = rows
            .into_iter()
            .take(100)
            .map(
                |(id, kind, subject, action, detail, actor, actor_kind, at)| api::HistoryEntry {
                    id,
                    kind,
                    subject,
                    action,
                    detail,
                    actor: api::Actor {
                        id: actor,
                        kind: actor_kind,
                    },
                    changed_at: formatted(at),
                },
            )
            .collect();
        Ok(api::History {
            contract: CONTRACT.into(),
            next_cursor: items.last().map(|i| i.id).filter(|_| partial),
            items,
            partial,
            limit: 100,
        })
    }

    pub(super) async fn overview(&self, a: &mut Access) -> Result<api::Overview> {
        let today = self.usage_groups(a, 1).await?;
        let mut roles = Vec::new();
        for role in Role::ALL {
            roles.push(self.role_status(a, role, &today).await?);
        }
        let accounts = self.accounts(a).await?;
        let setup = api::Setup {
            account_connected: accounts.iter().any(|x| x.connected),
            models_chosen: roles.iter().any(|r| r.state != api::RoleState::Off),
            working: roles.iter().any(|r| r.state == api::RoleState::Working),
        };
        Ok(api::Overview {
            contract: CONTRACT.into(),
            roles,
            accounts,
            worker: self.worker(a).await?,
            index: self.index_view(a).await?,
            setup,
        })
    }
}
