//! `GET /scoreboard`: user-population aggregates for one window. Probe,
//! internal, setup and replay recalls are counted apart and never enter a
//! user figure; retired labels are excluded by the eligible feedback view.
//! A figure that cannot be computed is `null` with a reason, never zero.
use super::*;

const SOURCES: &str = "memory_capture_sources s JOIN memory_facade_bindings sb ON sb.id=s.binding_id WHERE sb.account_id=$2";
const MAX_WINDOW_DAYS: i64 = 90;

impl Insight {
    pub async fn scoreboard(&self, s: &Scope, f: &Fence, query: Option<&str>) -> Result<Value> {
        let p = params(query, &["window_days", "bucket"])?;
        let days = match p.get("window_days") {
            Some(v) => v.parse::<i64>().map_err(|_| Error::Invalid)?,
            None => 30,
        };
        let bucket = p.get("bucket").map(String::as_str).unwrap_or("day");
        if !(1..=MAX_WINDOW_DAYS).contains(&days) || !matches!(bucket, "day" | "week") {
            return Err(Error::Invalid);
        }
        let mut a = self.store.access(s, f, "memory.inspect", false).await?;
        let end: OffsetDateTime = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&mut *a.tx)
            .await?;
        let start = end - time::Duration::days(days);
        let sql = include_str!("scoreboard.sql")
            .replace("{RECEIPT_PURPOSE}", RECEIPT_PURPOSE)
            .replace("{SOURCES}", SOURCES);
        let v: Value = sqlx::query_scalar(&sql)
            .bind(s.binding_id)
            .bind(s.tenant_id)
            .bind(&s.sensitivities)
            .bind(start)
            .bind(end)
            .bind(bucket)
            .fetch_one(&mut *a.tx)
            .await?;
        let missing_grades: bool =
            sqlx::query_scalar(include_str!("../quality/missing_grades.sql"))
                .bind(s.binding_id)
                .bind(end)
                .fetch_one(&mut *a.tx)
                .await?;
        let mut corpus = crate::memory::health::corpus(&mut a.tx, s).await?;
        a.commit().await?;
        let n = |v: &Value, k: &str| v[k].as_i64().unwrap_or(0);
        let share = |num: i64, den: i64| (den > 0).then(|| num as f64 / den as f64);
        let mut missing = vec![];
        let (injections, positive, negative, mixed) = (
            n(&v, "injections"),
            n(&v, "positive"),
            n(&v, "negative"),
            n(&v, "mixed"),
        );
        let decided = positive + negative + mixed;
        let usefulness_rate = share(positive, decided);
        let usefulness_coverage = share(decided, injections);
        if injections == 0 {
            missing.push(
                json!({"figure":"usefulness_coverage","reason":"no_user_deliveries_in_window"}),
            );
        }
        if usefulness_rate.is_none() {
            missing.push(
                json!({"figure":"usefulness_rate","reason":"no_judged_user_deliveries_in_window"}),
            );
        }
        let mut briefing = v["briefing"].clone();
        briefing["missing_grade_telemetry"] = json!(missing_grades);
        let rated = n(&briefing, "helpful") + n(&briefing, "mixed") + n(&briefing, "unhelpful");
        let known = n(&briefing, "passed") + n(&briefing, "failed");
        briefing["unknown_receipts"] = json!(n(&briefing, "receipts") - n(&briefing, "confirmed"));
        briefing["confirmation_coverage"] =
            json!(share(n(&briefing, "confirmed"), n(&briefing, "receipts")));
        briefing["unrated"] = json!(n(&briefing, "shown") - rated);
        briefing["rating_coverage"] = json!(share(rated, n(&briefing, "shown")));
        briefing["unknown_outcomes"] = json!(n(&briefing, "briefings") - known);
        briefing["outcome_coverage"] = json!(share(known, n(&briefing, "briefings")));
        let c = &v["candidates"];
        let (promoted, merged, rejected) = (n(c, "promoted"), n(c, "merged"), n(c, "rejected"));
        let promotion_rate = share(promoted + merged, promoted + merged + rejected);
        if promotion_rate.is_none() {
            missing.push(
                json!({"figure":"promotion_rate","reason":"no_decided_candidates_in_window"}),
            );
        }
        // Retrieval quality is measured by recall benchmarks and the scorecard,
        // not re-derived from delivery counts here.
        missing.push(json!({"figure":"retrieval","reason":"reported_by_recall_benchmarks"}));
        let pending: i64 = c["pending"].as_i64().unwrap_or(0) + c["deferred"].as_i64().unwrap_or(0);
        corpus["candidates_in_window"] = json!(n(c, "candidates"));
        corpus["undecided_candidates_in_window"] = json!(pending);
        Ok(json!({
            "window": {
                "generated_at": formatted(end),
                "window_start": formatted(start),
                "window_end": formatted(end),
                "window_days": days,
                "bucket": bucket,
            },
            "population": {
                "purpose": "user",
                "excluded": EXCLUDED,
                "retired_labels_excluded": true,
            },
            "corpus": corpus,
            "recalls": {
                "recalls": n(&v, "recalls"),
                "hook": n(&v, "hook_recalls"),
                "on_demand": n(&v, "recalls") - n(&v, "hook_recalls"),
                "empty": n(&v, "empty_recalls"),
            },
            "automatic_briefing": briefing,
            "usefulness": {
                "injections": injections,
                "decided_injections": decided,
                "positive": positive,
                "negative": negative,
                "mixed": mixed,
                "unknown": injections - decided,
                "usefulness_rate": usefulness_rate,
                "usefulness_coverage": usefulness_coverage,
            },
            "promotion": {
                "candidates": n(c, "candidates"),
                "pending": n(c, "pending"),
                "deferred": n(c, "deferred"),
                "promoted": promoted,
                "rejected": rejected,
                "merged": merged,
                "promotion_rate": promotion_rate,
            },
            "retrieval": null,
            "pipeline": v["pipeline"],
            "excluded_traffic": v["excluded"],
            "series": v["series"],
            "missing": missing,
        }))
    }
}
