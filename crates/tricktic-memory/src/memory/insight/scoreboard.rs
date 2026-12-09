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
        let sql = format!(
            "WITH r0 AS (SELECT r.*,{RECEIPT_PURPOSE} AS class FROM memory_retrieval_receipts r WHERE r.binding_id=$1 AND r.created_at>=$4 AND r.created_at<$5 AND NOT r.invalidated), \
             users AS (SELECT * FROM r0 WHERE class='user' AND NOT withheld AND (session_id IS NULL OR NOT EXISTS(SELECT 1 FROM {SOURCES} AND s.actor_id=r0.actor_id AND s.session_id=r0.session_id AND (s.excluded OR s.erased)))), \
             deliveries AS (SELECT u.id,u.created_at,e.v->>'id' AS item_id FROM users u CROSS JOIN LATERAL jsonb_array_elements(CASE WHEN jsonb_typeof(u.selection)='array' THEN u.selection ELSE '[]'::jsonb END) e(v)), \
             labels AS (SELECT DISTINCT ON (f.receipt_id,f.item_id) f.receipt_id,f.item_id,f.signal FROM memory_feedback_eligible f JOIN users u ON u.id=f.receipt_id WHERE f.binding_id=$1 \
              ORDER BY f.receipt_id,f.item_id,CASE f.source WHEN 'explicit.v1' THEN 0 WHEN 'feedback.v1' THEN 1 WHEN 'judged.v1' THEN 2 WHEN 'implicit.v2' THEN 3 ELSE 4 END,f.recorded_at DESC), \
             labelled AS (SELECT d.created_at,l.signal FROM deliveries d LEFT JOIN labels l ON l.receipt_id=d.id AND l.item_id=d.item_id), \
             candidates AS (SELECT c.status FROM memory_write_candidates c WHERE c.binding_id=$1 AND c.created_at>=$4 AND c.created_at<$5 AND c.sensitivity=ANY($3) \
              AND NOT EXISTS(SELECT 1 FROM {SOURCES} AND s.incarnation=ANY(c.source_incarnations) AND s.internal)), \
             buckets AS (SELECT generate_series(date_trunc($6,$4 AT TIME ZONE 'UTC'),date_trunc($6,$5 AT TIME ZONE 'UTC'),('1 '||$6)::interval) AS bucket), \
             per_recall AS (SELECT date_trunc($6,created_at AT TIME ZONE 'UTC') AS bucket,count(*) AS recalls,count(*) FILTER (WHERE hook) AS hook,count(*) FILTER (WHERE NOT hook) AS on_demand FROM users GROUP BY 1), \
             per_delivery AS (SELECT date_trunc($6,created_at AT TIME ZONE 'UTC') AS bucket,count(*) AS injections,count(*) FILTER (WHERE signal='positive') AS positive,count(*) FILTER (WHERE signal='negative') AS negative,count(*) FILTER (WHERE signal='mixed') AS mixed FROM labelled GROUP BY 1) \
             SELECT jsonb_build_object( \
              'recalls',(SELECT count(*) FROM users), \
              'hook_recalls',(SELECT count(*) FROM users WHERE hook), \
              'empty_recalls',(SELECT count(*) FROM users WHERE jsonb_typeof(selection) IS DISTINCT FROM 'array' OR jsonb_array_length(selection)=0), \
              'injections',(SELECT count(*) FROM labelled), \
              'positive',(SELECT count(*) FROM labelled WHERE signal='positive'), \
              'negative',(SELECT count(*) FROM labelled WHERE signal='negative'), \
              'mixed',(SELECT count(*) FROM labelled WHERE signal='mixed'), \
              'excluded',(SELECT coalesce(jsonb_object_agg(class,n),'{{}}'::jsonb) FROM (SELECT class,count(*) AS n FROM r0 WHERE class<>'user' GROUP BY class) z), \
              'candidates',(SELECT jsonb_build_object('candidates',count(*),'pending',count(*) FILTER (WHERE status='pending'),'deferred',count(*) FILTER (WHERE status='deferred'),'promoted',count(*) FILTER (WHERE status='promoted'),'rejected',count(*) FILTER (WHERE status='rejected'),'merged',count(*) FILTER (WHERE status='merged')) FROM candidates), \
              'pipeline',(SELECT jsonb_build_object('queued_jobs',count(*) FILTER (WHERE state='queued'),'running_jobs',count(*) FILTER (WHERE state='running'),'failed_jobs_in_window',count(*) FILTER (WHERE state='failed' AND updated_at>=$4)) FROM memory_jobs WHERE binding_id=$1), \
              'series',(SELECT coalesce(jsonb_agg(jsonb_build_object('start',to_char(b.bucket,'YYYY-MM-DD'),'recalls',coalesce(r.recalls,0),'hook',coalesce(r.hook,0),'on_demand',coalesce(r.on_demand,0),'injections',coalesce(d.injections,0),'positive',coalesce(d.positive,0),'negative',coalesce(d.negative,0),'mixed',coalesce(d.mixed,0)) ORDER BY b.bucket),'[]'::jsonb) \
               FROM buckets b LEFT JOIN per_recall r ON r.bucket=b.bucket LEFT JOIN per_delivery d ON d.bucket=b.bucket))"
        );
        let v: Value = sqlx::query_scalar(&sql)
            .bind(s.binding_id)
            .bind(s.tenant_id)
            .bind(&s.sensitivities)
            .bind(start)
            .bind(end)
            .bind(bucket)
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
