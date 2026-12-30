//! Content-free presentation of the existing scorecard; never invent evidence.
use super::*;
pub const VERSION: &str = "memory.scorecard-report/v1";
const KEYS: [(&str, &str); 4] = [
    ("overall", "overall"),
    ("used", "triggering"),
    ("helping", "results"),
    ("looked_after", "improvement"),
];

pub fn metric(value: Option<f64>, reason: &str) -> Value {
    json!({"value":value,"reason":value.is_none().then_some(reason)})
}
fn values(scores: &Value) -> serde_json::Map<String, Value> {
    let mut values = serde_json::Map::new();
    for (label, key) in KEYS {
        let reason = match label {
            "overall" => "The overall score needs both use and helping evidence.".to_owned(),
            "used" => used_reason(scores),
            "helping" => helping_reason(scores),
            _ => "Maintenance evidence is unavailable for this snapshot.".to_owned(),
        };
        values.insert(label.into(), metric(scores[key].as_f64(), &reason));
    }
    values
}

fn count(v: &Value) -> u64 {
    v.as_f64().unwrap_or(0.0).round() as u64
}

fn used_reason(scores: &Value) -> String {
    if scores["triggering_status"] == "near_empty_injection" {
        return "Automatic memory is nearly silent: fewer than 10% of at least 20 eligible hook lookups returned memory in the last 24 hours.".into();
    }
    let q = &scores["injection_quality"];
    if scores["triggering_status"] != "not_enough_checked" {
        return "No eligible sessions or assessed automatic injections were recorded for this day."
            .into();
    }
    format!("Not enough checked yet: {} of {} automatically shown memories in the last seven days have a clear verdict; this descriptive score needs more judgments. Selective missing labels and repeated sessions prevent a population confidence claim (legacy display tolerance {:.0} points).",
        count(&q["decided"]), count(&q["injected"]), q["max_margin"].as_f64().unwrap_or(0.0) * 100.0)
}

fn helping_reason(scores: &Value) -> String {
    let h = &scores["helping_evidence"];
    if !h.is_object() {
        return "Fewer than 100 usable quality judgments were recorded in the last seven days."
            .into();
    }
    format!("Not enough yet: {} of {} memories judged with a clear verdict in the last seven days ({} more were checked, but the grader couldn't tell). {} is a display threshold, not statistical confidence (legacy tolerance {:.1} points).",
        count(&h["judged"]), h["minimum"], count(&h["cant_tell"]), h["minimum"], h["max_margin"].as_f64().unwrap_or(0.0) * 10.0)
}

fn score_reasons(scores: &Value) -> Vec<String> {
    let mut reasons = Vec::new();
    if scores["automatic_health"]["near_empty"] == true {
        reasons.push("Automatic memory is nearly silent despite hook traffic; inspect the relevance gate and lookup health.");
    }
    if scores["triggering"].as_f64().is_some_and(|n| n < 9.0) {
        reasons.push("Automatic injection precision or deliberate memory use is below target.");
    }
    if scores["triggering_penalty"]
        .as_f64()
        .is_some_and(|n| n > 0.0)
    {
        reasons.push("Slow memory selection or internal lookups reduced the use score.");
    }
    if scores["results"].as_f64().is_some_and(|n| n < 9.0) {
        reasons.push("The usefulness of recalled memories or measured savings are below target.");
    }
    if scores["results_headline"] == "near_empty_injection" {
        reasons.push("An A/B memory arm received almost no memory; its effort comparison cannot establish the benefit of useful memory.");
    }
    if scores["causal_half_missing"] == true {
        reasons.push("There is no usable comparison of sessions with and without memory yet.");
    }
    reasons.into_iter().map(str::to_owned).collect()
}

pub fn present(scores: &Value, inputs: &Value, rows: &[Value], day: time::Date) -> Value {
    let values = values(scores);
    let score_reasons = score_reasons(scores);
    let mut reasons = Vec::new();
    for (key, reason) in [
        (
            "thresholds_tuned",
            "No check adjusted when memory should be shown on this day.",
        ),
        (
            "audit_or_tune",
            "Newly accepted memories have not passed a quality review on this day.",
        ),
        (
            "live_precision_not_worse",
            "Recalled memories have not been shown to be as relevant as last week.",
        ),
        (
            "bounded_corpus_with_evidence",
            "Memory growth and cleanup have not both been checked.",
        ),
        (
            "no_old_pulse_alarms",
            "A clean health check without week-old alarms has not been shown.",
        ),
    ] {
        if inputs["improvement"][key] != true {
            reasons.push(reason);
        }
    }
    let mut trends = serde_json::Map::new();
    let mut trend_evidence = serde_json::Map::new();
    for days in [1, 7, 30] {
        let before = (day - time::Duration::days(days)).to_string();
        let prior = rows.iter().find(|r| {
            r["day"] == before && r["definitions_version"] == scorecard::DEFINITIONS_VERSION
        });
        trend_evidence.insert(
            days.to_string(),
            prior.map_or(Value::Null, |r| r["scores"]["evidence"].clone()),
        );
        let mut changes = serde_json::Map::new();
        for (label, key) in KEYS {
            let delta = scores[key]
                .as_f64()
                .zip(prior.and_then(|r| r["scores"][key].as_f64()))
                .map(|(a, b)| a - b);
            changes.insert(
                label.into(),
                metric(
                    delta,
                    "A comparable score on the exact earlier day is missing.",
                ),
            );
        }
        trends.insert(days.to_string(), json!(changes));
    }
    let mut reasons: Vec<String> = score_reasons
        .iter()
        .cloned()
        .chain(reasons.into_iter().map(str::to_owned))
        .collect();
    let counts = session_counts(inputs);
    if let Some(reason) = missing_capture_reason(&counts) {
        reasons.push(reason);
    }
    let mut value = json!({"automatic_health":inputs["automatic_health"],"lookup_reliability":inputs["lookup_reliability"],"automatic_injection":inputs["live_quality"]["daily"]["automatic"],"session_counts":counts,"scores":values,"trends":trends,"reasons":reasons,"score_reasons":score_reasons,"latest_benchmark":{"value":null,"reason":"The daily score does not include benchmark results yet."}});
    // Earlier definitions carry no poolable evidence and are never relabelled.
    if scores["evidence"].is_object() {
        value["definitions_version"] = json!(scorecard::DEFINITIONS_VERSION);
        value["helping_evidence"] = scores["helping_evidence"].clone();
        value["injection_quality"] = scores["injection_quality"].clone();
        value["evidence"] = scores["evidence"].clone();
        value["report_release"] = scores["evidence"]["report_release"].clone();
        value["trend_evidence"] = json!(trend_evidence);
    }
    value
}

/// Counts are assigned to one binding before aggregation, using account,
/// actor and session identity. No session IDs or content enter reports.
fn session_counts(inputs: &Value) -> Value {
    json!({"total":inputs["sessions"],"without_capture":inputs["sessions_without_capture"],
        "rule":"one_account_actor_session_prefer_project",
        "explanation":"Sessions without a capture record count toward memory use, but cannot be graded or measured for effort. They may be outside a repository, excluded from capture, or too short to produce a handoff; lookup metadata does not distinguish these causes."})
}

fn missing_capture_reason(counts: &Value) -> Option<String> {
    let missing = counts["without_capture"].as_u64()?;
    let total = counts["total"].as_u64()?;
    (missing > 0).then(|| format!("Sessions without capture: {missing} of {total}. Memory lookups are counted, but these sessions cannot be graded or measured for effort. They may be outside a repository, excluded from capture, or too short; the cause is not recorded."))
}

/// Account trend: the pooled score now against the pooled score on the exact
/// earlier day, over the projects that have v5 evidence on both days.
fn pooled_trend(projects: &[Value], days: &str) -> Value {
    let (now, before): (Vec<_>, Vec<_>) = projects
        .iter()
        .filter(|p| p["trend_evidence"][days].is_object())
        .map(|p| (p["evidence"].clone(), p["trend_evidence"][days].clone()))
        .unzip();
    let now = scorecard::pooled(&now).map(|e| scorecard::from_evidence(&e));
    let before = scorecard::pooled(&before).map(|e| scorecard::from_evidence(&e));
    let mut values = serde_json::Map::new();
    for (label, key) in KEYS {
        let delta = now
            .as_ref()
            .and_then(|n| n[key].as_f64())
            .zip(before.as_ref().and_then(|b| b[key].as_f64()))
            .map(|(a, b)| a - b);
        values.insert(
            label.into(),
            metric(
                delta,
                "A comparable account score on the exact earlier day is missing.",
            ),
        );
    }
    json!(values)
}

pub fn aggregate(projects: &[Value]) -> Value {
    let evidence: Vec<_> = projects.iter().map(|p| p["evidence"].clone()).collect();
    let pooled = scorecard::pooled(&evidence).map(|e| scorecard::from_evidence(&e));
    let (scores, trends) = if let Some(pooled) = &pooled {
        let mut trends = serde_json::Map::new();
        for days in ["1", "7", "30"] {
            trends.insert(days.into(), pooled_trend(projects, days));
        }
        (values(pooled), trends)
    } else {
        // Projects stored with earlier definitions: an explicit gap, never a blend.
        let reason = "Some included projects were stored with earlier scorecard definitions; the account score starts with the first summary with the current scorecard definitions.";
        let gap = || {
            json!(KEYS
                .iter()
                .map(|(label, _)| ((*label).to_owned(), metric(None, reason)))
                .collect::<serde_json::Map<_, _>>())
        };
        let mut trends = serde_json::Map::new();
        for days in ["1", "7", "30"] {
            trends.insert(days.into(), gap());
        }
        (gap().as_object().unwrap().clone(), trends)
    };
    let mut weekly = serde_json::Map::new();
    for key in ["saves", "rejections", "cleanup"] {
        let values: Vec<_> = projects
            .iter()
            .filter_map(|p| p["weekly"][key]["value"].as_f64())
            .collect();
        weekly.insert(
            key.into(),
            metric(
                (!projects.is_empty() && values.len() == projects.len())
                    .then(|| values.iter().sum()),
                "A full seven days of activity is not available for every project.",
            ),
        );
    }
    // Project score reasons describe project scores; the account has its own.
    let pooled_score = pooled.is_some();
    let mut reasons: std::collections::BTreeSet<String> = projects
        .iter()
        .flat_map(|p| {
            let own: Vec<&Value> = p["score_reasons"]
                .as_array()
                .into_iter()
                .flatten()
                .collect();
            p["reasons"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(move |r| !pooled_score || !own.contains(r))
        })
        .filter_map(Value::as_str)
        .filter(|s| !s.starts_with("Sessions without capture:"))
        .map(str::to_owned)
        .collect();
    if let Some(pooled) = &pooled {
        reasons.extend(score_reasons(pooled));
    }
    let mut counts = session_counts(&Value::Null);
    for key in ["total", "without_capture"] {
        let numbers: Vec<_> = projects
            .iter()
            .filter_map(|p| p["session_counts"][key].as_u64())
            .collect();
        counts[key] = json!((!projects.is_empty() && numbers.len() == projects.len())
            .then(|| numbers.iter().sum::<u64>()));
    }
    if let Some(reason) = missing_capture_reason(&counts) {
        reasons.insert(reason);
    }
    let mut value = json!({"session_counts":counts,"scores":scores,"trends":trends,"weekly":weekly,"reasons":reasons,"latest_benchmark":{"value":null,"reason":"The daily score does not include benchmark results yet."}});
    if let Some(pooled) = &pooled {
        value["definitions_version"] = json!(scorecard::DEFINITIONS_VERSION);
        value["aggregation"] = json!("pooled_counts");
        value["helping_evidence"] = pooled["helping_evidence"].clone();
        value["injection_quality"] = pooled["injection_quality"].clone();
        value["evidence"] = pooled["evidence"].clone();
        value["report_release"] = pooled["evidence"]["report_release"].clone();
        value["projects_helping"] = json!({"with_score":projects.iter().filter(|p| p["scores"]["helping"]["value"].is_number()).count(),
            "not_enough_yet":projects.iter().filter(|p| p["scores"]["helping"]["value"].is_null()).count()});
    }
    if !projects.is_empty() && projects.iter().all(|p| p["judge_queue"].is_object()) {
        let mut queue = json!({});
        for key in [
            "pending",
            "submitted",
            "settled",
            "switched_off",
            "denied",
            "conflict",
            "not_found",
            "renewed",
            "retrying",
            "over_one_hour",
            "over_one_day",
            "submitted_quota_failures",
            "unknown_7d",
        ] {
            queue[key] = json!(projects
                .iter()
                .filter_map(|p| p["judge_queue"][key].as_u64())
                .sum::<u64>());
        }
        let mut paused = Vec::new();
        for project in projects {
            if let Some(accounts) =
                project["judge_queue"]["background"]["paused_accounts"].as_array()
            {
                for account in accounts {
                    if !paused.contains(account) {
                        paused.push(account.clone());
                    }
                }
            }
        }
        if projects
            .iter()
            .all(|p| p["judge_queue"]["enabled"].is_boolean())
        {
            queue["enabled"] = json!(projects.iter().any(|p| p["judge_queue"]["enabled"] == true));
        }
        queue["background"] = json!({"stalled":projects.iter().any(|p|p["judge_queue"]["background"]["stalled"]==true),"waiting":projects.iter().filter_map(|p|p["judge_queue"]["background"]["waiting"].as_u64()).sum::<u64>(),"paused_accounts":paused});
        queue["oldest_age_seconds"] = json!(projects
            .iter()
            .filter_map(|p| p["judge_queue"]["oldest_age_seconds"].as_f64())
            .max_by(f64::total_cmp));
        value["reasons"].as_array_mut().unwrap().retain(|r| {
            !r.as_str().is_some_and(|s| {
                s.starts_with("The usefulness grader has ")
                    || s.starts_with("Background memory work is ")
            })
        });
        present_queue(&mut value, queue);
    }
    value
}

fn present_queue(value: &mut Value, queue: Value) {
    if queue["enabled"] == false {
        value["reasons"].as_array_mut().unwrap().push(json!(
            "Automatic usefulness checks are off. Explicit ratings remain available."
        ));
    } else if let Some(age) = queue["oldest_age_seconds"].as_f64() {
        let waiting =
            queue["pending"].as_u64().unwrap_or(0) + queue["submitted"].as_u64().unwrap_or(0);
        // Existing v1 clients display reasons without a coordinated upgrade.
        value["reasons"].as_array_mut().unwrap().push(json!(format!(
            "The usefulness grader has {waiting} waiting; the oldest has waited {:.0} minutes, including retries.",
            (age / 60.0).floor()
        )));
    }
    if queue["background"]["stalled"] == true {
        value["reasons"].as_array_mut().unwrap().push(json!("Background memory work is stalled: work has waited over an hour without a successful model call in the last hour."));
    }
    if let Some(accounts) = queue["background"]["paused_accounts"].as_array() {
        for account in accounts {
            value["reasons"].as_array_mut().unwrap().push(json!(format!(
                "Background memory work is paused for {}: account limited; {} {}.",
                account["provider"].as_str().unwrap_or("provider"),
                if account["reset_known"] == true {
                    "limited until"
                } else {
                    "next recovery check"
                },
                account["until"].as_str().unwrap_or("pending")
            )));
        }
    }
    value["judge_queue"] = queue;
}

impl Quality {
    pub async fn daily_summary(&self, s: &Scope, f: &Fence) -> Result<Value> {
        self.daily_summary_at(s, f, OffsetDateTime::now_utc().date())
            .await
    }
    pub(in crate::memory) async fn daily_summary_at(
        &self,
        s: &Scope,
        f: &Fence,
        day: time::Date,
    ) -> Result<Value> {
        let mut a = self
            .retrieval
            .store
            .access(s, f, "memory.inspect", false)
            .await?;
        let value = latest_daily(&mut a, day).await?;
        a.commit().await?;
        Ok(value)
    }
    pub async fn report(&self, s: &Scope, f: &Fence) -> Result<Value> {
        self.report_at(s, f, OffsetDateTime::now_utc()).await
    }
    pub(in crate::memory) async fn report_at(
        &self,
        s: &Scope,
        f: &Fence,
        now: OffsetDateTime,
    ) -> Result<Value> {
        let mut a = self
            .retrieval
            .store
            .access(s, f, "memory.inspect", false)
            .await?;
        let inputs = Self::inputs(&mut a.tx, a.scope.binding_id, now).await?;
        let rows = report_rows(&mut a, now.date()).await?;
        let mut value = present(&scorecard::scores(&inputs), &inputs, &rows, now.date());
        let queue = Self::judge_queue(&mut a).await?;
        present_queue(&mut value, queue);
        value["weekly"] = weekly(&mut a, now).await?;
        value["day"] = json!(now.date().to_string());
        value["partial"] = json!(true);
        value["daily_summary"] = latest_daily(&mut a, now.date()).await?;
        a.commit().await?;
        Ok(value)
    }
}

async fn latest_daily(a: &mut Access, day: time::Date) -> Result<Value> {
    Ok(sqlx::query_scalar::<_, Value>("SELECT report FROM memory_scorecard_summaries WHERE binding_id=$1 AND day<$2 ORDER BY day DESC LIMIT 1")
        .bind(a.scope.binding_id).bind(day).fetch_optional(&mut *a.tx).await?
        .unwrap_or_else(|| json!({"value":null,"reason":"No daily summary has been stored; the quality schedule must complete a daily snapshot first."})))
}

pub(super) async fn report_rows(a: &mut Access, day: time::Date) -> Result<Vec<Value>> {
    Ok(sqlx::query_scalar("SELECT jsonb_build_object('day',day,'scores',scores,'definitions_version',definitions_version) FROM memory_scorecards WHERE binding_id=$1 AND day BETWEEN $2::date-30 AND $2 ORDER BY day DESC")
        .bind(a.scope.binding_id).bind(day).fetch_all(&mut *a.tx).await?)
}
pub(super) async fn weekly(a: &mut Access, to: OffsetDateTime) -> Result<Value> {
    let registered: OffsetDateTime =
        sqlx::query_scalar("SELECT registered_at FROM memory_facade_bindings WHERE id=$1")
            .bind(a.scope.binding_id)
            .fetch_one(&mut *a.tx)
            .await?;
    let counts: Value = sqlx::query_scalar(include_str!("report_weekly.sql"))
        .bind(a.scope.binding_id)
        .bind(to - time::Duration::days(7))
        .bind(to)
        .fetch_one(&mut *a.tx)
        .await?;
    let mut result = json!({"from":(to-time::Duration::days(7)).to_string(),"to":to.to_string()});
    for key in ["saves", "rejections", "cleanup"] {
        result[key] = metric(
            (registered <= to - time::Duration::days(7))
                .then(|| counts[key].as_f64())
                .flatten(),
            "This project has not been observed for a full seven days.",
        );
    }
    Ok(result)
}

/// Called in the snapshot transaction, after its immutable score row exists.
pub(super) async fn save_daily(a: &mut Access, to: OffsetDateTime) -> Result<()> {
    let day = (to - time::Duration::days(1)).date();
    let (scores, inputs): (Value, Option<Value>) = sqlx::query_as(
        "SELECT scores,inputs FROM memory_scorecards WHERE binding_id=$1 AND day=$2",
    )
    .bind(a.scope.binding_id)
    .bind(day)
    .fetch_one(&mut *a.tx)
    .await?;
    let rows = report_rows(a, day).await?;
    let mut report = present(&scores, &inputs.unwrap_or(Value::Null), &rows, day);
    report["weekly"] = weekly(a, to).await?;
    report["contract_version"] = json!(VERSION);
    report["day"] = json!(day.to_string());
    report["partial"] = json!(false);
    sqlx::query("INSERT INTO memory_scorecard_summaries(binding_id,day,report) VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
        .bind(a.scope.binding_id).bind(day).bind(report).execute(&mut *a.tx).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn report_arithmetic_and_missing_are_explicit() {
        let d = time::Date::from_calendar_date(2026, time::Month::October, 10).unwrap();
        let rows = vec![
            json!({"day":"2026-10-09","definitions_version":scorecard::DEFINITIONS_VERSION,"scores":{"overall":4}}),
        ];
        let p = present(&json!({"overall":7}), &Value::Null, &rows, d);
        assert_eq!(p["trends"]["1"]["overall"]["value"], 3.0);
        assert!(p["trends"]["7"]["overall"]["value"].is_null());
        assert!(p["scores"]["helping"]["reason"].is_string());
        // Stored before v5: no evidence, so the account says so instead of blending.
        let old = aggregate(&[p.clone(), p]);
        assert!(old["scores"]["overall"]["value"].is_null());
        assert!(old["scores"]["helping"]["reason"]
            .as_str()
            .unwrap()
            .contains("earlier scorecard definitions"));
        assert!(old["helping_evidence"].is_null());
        assert!(aggregate(&[])["scores"]["overall"]["value"].is_null());
    }
    fn inputs(positive: u64, mixed: u64, negative: u64) -> Value {
        json!({"sessions":10,"internal_recalls":0,
          "live_quality":{"daily":{"deliberate_use":{"sessions_with_deliberate_use":5},"rerank":{"timeouts":0,"lookups":20}},
            "causal_ab":{"status":"no_data","conclusion":"no_data"}},
          "injection_7d":{"injected":40,"positive":20,"mixed":0,"negative":4,"cant_tell":6},
          "judged_7d":{"positive":positive,"mixed":mixed,"negative":negative,"cant_tell":50},
          "improvement":{"thresholds_tuned":true}})
    }
    #[test]
    fn account_pools_counts_and_projects_below_the_minimum_say_not_enough_yet() {
        let d = time::Date::from_calendar_date(2026, time::Month::October, 15).unwrap();
        let project = |i: &Value| present(&scorecard::scores(i), i, &[], d);
        let busy = project(&inputs(30, 13, 2));
        let quiet = project(&inputs(25, 4, 0));
        assert!(busy["scores"]["helping"]["value"].is_number());
        assert!(quiet["scores"]["helping"]["value"].is_null());
        let why = quiet["scores"]["helping"]["reason"].as_str().unwrap();
        assert!(why.starts_with("Not enough yet: 29 of 43"), "{why}");
        assert!(why.contains("50 more were checked, but the grader couldn't tell"));
        assert!(quiet["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r
                != "The usefulness of recalled memories or measured savings are below target."));
        let account = aggregate(&[busy.clone(), quiet.clone()]);
        assert_eq!(account["aggregation"], "pooled_counts");
        assert_eq!(account["helping_evidence"]["judged"], 74.0);
        assert_eq!(account["helping_evidence"]["cant_tell"], 100.0);
        let helped = (55.0 + 8.5) / 74.0;
        assert!(
            (account["scores"]["helping"]["value"].as_f64().unwrap() - 10.0 * helped).abs() < 1e-9
        );
        assert_eq!(account["projects_helping"]["with_score"], 1);
        assert_eq!(account["projects_helping"]["not_enough_yet"], 1);
        // Coverage and assessed precision, pooled: 40 of 80 decided, 40 of 48 decided helped.
        assert_eq!(account["injection_quality"]["coverage"], 0.6);
        assert!(
            (account["injection_quality"]["assessed_precision"]
                .as_f64()
                .unwrap()
                - 40.0 / 48.0)
                .abs()
                < 1e-9
        );
        assert_eq!(account["injection_quality"]["cant_tell"], 12.0);
        // A project reason about its own thin sample is not an account reason.
        assert!(account["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| !r.as_str().unwrap().starts_with("Not enough yet")));
        assert!(account["trends"]["1"]["helping"]["value"].is_null());
    }
    #[test]
    fn account_trends_compare_the_same_projects_on_the_exact_earlier_day() {
        let d = time::Date::from_calendar_date(2026, time::Month::October, 15).unwrap();
        let earlier = |i: &Value| json!({"day":"2026-10-14","definitions_version":scorecard::DEFINITIONS_VERSION,"scores":scorecard::scores(i)});
        let a = present(
            &scorecard::scores(&inputs(30, 13, 2)),
            &Value::Null,
            &[earlier(&inputs(20, 13, 12))],
            d,
        );
        let b = present(
            &scorecard::scores(&inputs(25, 4, 0)),
            &Value::Null,
            &[earlier(&inputs(25, 4, 0))],
            d,
        );
        let new = present(&scorecard::scores(&inputs(1, 0, 0)), &Value::Null, &[], d);
        let account = aggregate(&[a, b, new]);
        let now = (55.0 + 8.5) / 74.0;
        let before = (45.0 + 8.5) / 74.0;
        let change = account["trends"]["1"]["helping"]["value"].as_f64().unwrap();
        assert!((change - 10.0 * (now - before)).abs() < 1e-9, "{change}");
        assert!(account["trends"]["7"]["helping"]["value"].is_null());
    }
    #[test]
    fn usefulness_queue_summary_sums_scopes_and_keeps_the_oldest_wait() {
        let mut one = json!({"reasons":[]});
        present_queue(
            &mut one,
            json!({"pending":3,"submitted":2,"oldest_age_seconds":7200}),
        );
        let mut two = json!({"reasons":[]});
        present_queue(
            &mut two,
            json!({"pending":4,"submitted":1,"oldest_age_seconds":3600}),
        );
        let summary = aggregate(&[one, two]);
        assert_eq!(summary["judge_queue"]["pending"], 7);
        assert_eq!(summary["judge_queue"]["submitted"], 3);
        assert_eq!(summary["judge_queue"]["oldest_age_seconds"], 7200.0);
        assert_eq!(summary["reasons"].as_array().unwrap().len(), 1);
        assert!(summary["reasons"][0]
            .as_str()
            .unwrap()
            .contains("10 waiting"));
        assert!(aggregate(&[json!({})])["judge_queue"].is_null());
    }
    #[test]
    fn all_trend_windows_require_matching_definitions_and_exact_dates() {
        let day = time::Date::from_calendar_date(2026, time::Month::October, 10).unwrap();
        let rows = vec![
            json!({"day":"2026-10-09","definitions_version":"older","scores":{"overall":1}}),
            json!({"day":"2026-10-03","definitions_version":scorecard::DEFINITIONS_VERSION,"scores":{"overall":5}}),
            json!({"day":"2026-09-10","definitions_version":scorecard::DEFINITIONS_VERSION,"scores":{"overall":6}}),
        ];
        let p = present(&json!({"overall":4}), &Value::Null, &rows, day);
        assert!(p["trends"]["1"]["overall"]["value"].is_null());
        assert_eq!(p["trends"]["7"]["overall"]["value"], -1.0);
        assert_eq!(p["trends"]["30"]["overall"]["value"], -2.0);
        let one =
            json!({"weekly":{"saves":{"value":2},"rejections":{"value":0},"cleanup":{"value":3}}});
        let two =
            json!({"weekly":{"saves":{"value":5},"rejections":{"value":1},"cleanup":{"value":4}}});
        let sum = aggregate(&[one, two]);
        assert_eq!(sum["weekly"]["saves"]["value"], 7.0);
        assert_eq!(sum["weekly"]["rejections"]["value"], 1.0);
        assert_eq!(sum["weekly"]["cleanup"]["value"], 7.0);
    }
}
