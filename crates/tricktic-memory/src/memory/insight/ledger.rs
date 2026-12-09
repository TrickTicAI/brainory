//! `GET /injections` and `GET /write-decisions`: newest first, one snapshot
//! high-water mark per listing, keyset cursors. Rows the grant may not see
//! (another sensitivity, erased or deleted evidence) are left out.
use super::*;

/// An account's capture source for a session or incarnation (`$2` = account).
const SOURCES: &str = "memory_capture_sources s JOIN memory_facade_bindings sb ON sb.id=s.binding_id WHERE sb.account_id=$2";

impl Insight {
    /// One delivered memory per row: what a recall returned, to which session
    /// and run, at which rank and why (relevance), with the caller's purpose.
    pub async fn injections(&self, s: &Scope, f: &Fence, query: Option<&str>) -> Result<Value> {
        let p = params(
            query,
            &[
                "limit",
                "cursor",
                "snapshot_revision",
                "purpose",
                "session_id",
                "run_id",
                "since",
                "until",
                "delivery",
                "include_diagnostics",
            ],
        )?;
        let filters = Filters::parse(&p)?;
        let delivery = p.get("delivery").filter(|v| !v.is_empty()).cloned();
        if delivery
            .as_deref()
            .is_some_and(|v| !matches!(v, "hook" | "on_demand"))
            || p.get("include_diagnostics")
                .is_some_and(|v| !matches!(v.as_str(), "true" | "false"))
        {
            return Err(Error::Invalid);
        }
        let mut a = self.store.access(s, f, "memory.inspect", false).await?;
        let now: OffsetDateTime = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&mut *a.tx)
            .await?;
        let snapshot = filters.high_water(now)?;
        let rows = if filters.matches_nothing {
            vec![]
        } else {
            let sql = format!(
                "WITH x AS (SELECT r.id,r.created_at,r.session_id,r.hook,r.actor_id,e.ord,e.v,{RECEIPT_PURPOSE} AS purpose \
                 FROM memory_retrieval_receipts r CROSS JOIN LATERAL jsonb_array_elements(CASE WHEN jsonb_typeof(r.selection)='array' THEN r.selection ELSE '[]'::jsonb END) WITH ORDINALITY e(v,ord) \
                 WHERE r.binding_id=$1 AND r.created_at<=$4 \
                 AND ($11::timestamptz IS NULL OR r.created_at>=$11) AND ($12::timestamptz IS NULL OR r.created_at<$12) \
                 AND ($9::uuid IS NULL OR r.session_id=$9) AND ($14::text IS NULL OR r.hook=($14='hook')) \
                 AND ($10::uuid IS NULL OR EXISTS(SELECT 1 FROM {SOURCES} AND s.actor_id=r.actor_id AND s.session_id=r.session_id AND s.run_id=$10)) \
                 AND ($5::timestamptz IS NULL OR r.created_at<$5 OR (r.created_at=$5 AND (r.id<$6 OR (r.id=$6 AND e.ord>$7))))), \
                 y AS (SELECT x.*,EXISTS(SELECT 1 FROM memory_item_versions v WHERE v.tenant_id=$2 AND v.id=x.v->>'id' AND v.sensitivity=ANY($3) AND v.payload IS NOT NULL) AS item, \
                 EXISTS(SELECT 1 FROM memory_write_candidates c WHERE c.tenant_id=$2 AND c.id=x.v->>'id' AND c.sensitivity=ANY($3) AND c.payload IS NOT NULL) AS candidate FROM x WHERE ($8::text IS NULL OR x.purpose=$8)) \
                 SELECT y.id,y.created_at,y.ord,y.purpose,y.hook,y.session_id,y.item,y.v->>'id' AS memory_id,y.v->'revision' AS revision,y.v->'relevance_score' AS relevance, \
                 (SELECT s.run_id FROM {SOURCES} AND s.actor_id=y.actor_id AND s.session_id=y.session_id AND s.run_id IS NOT NULL ORDER BY s.registered_at,s.id LIMIT 1) AS run_id \
                 FROM y WHERE y.item OR y.candidate ORDER BY y.created_at DESC,y.id DESC,y.ord LIMIT $13"
            );
            sqlx::query(&sql)
                .bind(s.binding_id)
                .bind(s.tenant_id)
                .bind(&s.sensitivities)
                .bind(snapshot)
                .bind(filters.cursor.map(|c| c.at))
                .bind(filters.cursor.map(|c| c.id))
                .bind(filters.cursor.map_or(0, |c| c.ordinal))
                .bind(&filters.purpose)
                .bind(filters.session)
                .bind(filters.run)
                .bind(filters.since)
                .bind(filters.until)
                .bind(filters.limit + 1)
                .bind(&delivery)
                .fetch_all(&mut *a.tx)
                .await?
        };
        a.commit().await?;
        let more = rows.len() as i64 > filters.limit;
        let mut last = None;
        let mut out = vec![];
        for row in rows.into_iter().take(filters.limit as usize) {
            let id: Uuid = row.try_get("id")?;
            let at: OffsetDateTime = row.try_get("created_at")?;
            let ordinal: i64 = row.try_get("ord")?;
            let hook: bool = row.try_get("hook")?;
            let memory: Option<String> = row.try_get("memory_id")?;
            let delivery = if hook { "hook" } else { "on_demand" };
            let mut v = json!({
                "id": format!("{}:{ordinal}", id.simple()),
                "recall_id": id,
                "rank": ordinal,
                "injected_at": formatted(at),
                "purpose": row.try_get::<String, _>("purpose")?,
                "delivery": delivery,
                "source": delivery,
                "session_id": row.try_get::<Option<Uuid>, _>("session_id")?,
                "run_id": row.try_get::<Option<Uuid>, _>("run_id")?,
                "item_revision": row.try_get::<Option<Value>, _>("revision")?,
            });
            let key = if row.try_get::<bool, _>("item")? {
                "memory_item_id"
            } else {
                "memory_candidate_id"
            };
            v[key] = json!(memory);
            if let Some(score) = row
                .try_get::<Option<Value>, _>("relevance")?
                .filter(Value::is_number)
            {
                v["relevance_score"] = score;
            }
            out.push(v);
            last = Some(Cursor {
                snapshot,
                at,
                id,
                ordinal,
            });
        }
        Ok(json!({
            "injections": out,
            "next_cursor": if more { last.map(|c| c.encode()) } else { None },
            "snapshot_revision": micros(snapshot).to_string(),
            "filters": filters.echo(),
        }))
    }

    /// One consolidation decision per row: what a write became (add, update,
    /// supersede or noop), why (a reason code), and which candidate, item and
    /// predecessor it touched.
    pub async fn write_decisions(
        &self,
        s: &Scope,
        f: &Fence,
        query: Option<&str>,
    ) -> Result<Value> {
        let p = params(
            query,
            &[
                "limit",
                "cursor",
                "snapshot_revision",
                "purpose",
                "session_id",
                "run_id",
                "since",
                "until",
                "op",
                "include_diagnostics",
            ],
        )?;
        let filters = Filters::parse(&p)?;
        let op = p.get("op").filter(|v| !v.is_empty()).cloned();
        if op
            .as_deref()
            .is_some_and(|v| !matches!(v, "add" | "update" | "supersede" | "noop"))
            || p.get("include_diagnostics")
                .is_some_and(|v| !matches!(v.as_str(), "true" | "false"))
            || filters.cursor.is_some_and(|c| c.ordinal != 0)
        {
            return Err(Error::Invalid);
        }
        let mut a = self.store.access(s, f, "memory.inspect", false).await?;
        let now: OffsetDateTime = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&mut *a.tx)
            .await?;
        let snapshot = filters.high_water(now)?;
        let visible = "EXISTS(SELECT 1 FROM memory_item_versions v WHERE v.tenant_id=$2 AND v.id=%ID% AND v.sensitivity=ANY($3) AND v.payload IS NOT NULL)";
        let rows = if filters.matches_nothing {
            vec![]
        } else {
            let sql = format!(
                "WITH x AS (SELECT d.id,d.created_at,d.operation,d.reason,d.candidate_id,d.target_id,d.job_id,d.incarnations,r.reflection,c.status AS candidate_status,c.result_id, \
                 CASE WHEN EXISTS(SELECT 1 FROM {SOURCES} AND s.incarnation=ANY(d.incarnations) AND s.internal) THEN 'internal' ELSE 'user' END AS purpose \
                 FROM memory_consolidation_decisions d JOIN memory_consolidation_runs r ON r.job_id=d.job_id LEFT JOIN memory_write_candidates c ON c.id=d.candidate_id \
                 WHERE d.binding_id=$1 AND r.sensitivity=ANY($3) AND d.created_at<=$4 \
                 AND ($11::timestamptz IS NULL OR d.created_at>=$11) AND ($12::timestamptz IS NULL OR d.created_at<$12) AND ($7::text IS NULL OR d.operation=$7) \
                 AND ($9::uuid IS NULL OR EXISTS(SELECT 1 FROM {SOURCES} AND s.incarnation=ANY(d.incarnations) AND s.session_id=$9)) \
                 AND ($10::uuid IS NULL OR EXISTS(SELECT 1 FROM {SOURCES} AND s.incarnation=ANY(d.incarnations) AND s.run_id=$10)) \
                 AND ($5::timestamptz IS NULL OR d.created_at<$5 OR (d.created_at=$5 AND d.id<$6))) \
                 SELECT x.id,x.created_at,x.operation,x.reason,x.candidate_id,x.candidate_status,x.job_id,x.reflection,x.purpose, \
                 CASE WHEN x.result_id IS NOT NULL AND {result} THEN x.result_id END AS result_id, \
                 CASE WHEN x.target_id IS NOT NULL AND {target} THEN x.target_id END AS target_id, \
                 (SELECT s.session_id FROM {SOURCES} AND s.incarnation=ANY(x.incarnations) AND s.session_id IS NOT NULL ORDER BY s.registered_at,s.id LIMIT 1) AS session_id, \
                 (SELECT s.run_id FROM {SOURCES} AND s.incarnation=ANY(x.incarnations) AND s.run_id IS NOT NULL ORDER BY s.registered_at,s.id LIMIT 1) AS run_id \
                 FROM x WHERE ($8::text IS NULL OR x.purpose=$8) ORDER BY x.created_at DESC,x.id DESC LIMIT $13",
                result = visible.replace("%ID%", "x.result_id"),
                target = visible.replace("%ID%", "x.target_id"),
            );
            sqlx::query(&sql)
                .bind(s.binding_id)
                .bind(s.tenant_id)
                .bind(&s.sensitivities)
                .bind(snapshot)
                .bind(filters.cursor.map(|c| c.at))
                .bind(filters.cursor.map(|c| c.id))
                .bind(&op)
                .bind(&filters.purpose)
                .bind(filters.session)
                .bind(filters.run)
                .bind(filters.since)
                .bind(filters.until)
                .bind(filters.limit + 1)
                .fetch_all(&mut *a.tx)
                .await?
        };
        a.commit().await?;
        let more = rows.len() as i64 > filters.limit;
        let mut last = None;
        let mut out = vec![];
        for row in rows.into_iter().take(filters.limit as usize) {
            let id: Uuid = row.try_get("id")?;
            let at: OffsetDateTime = row.try_get("created_at")?;
            let op: String = row.try_get("operation")?;
            let reason: String = row.try_get("reason")?;
            let result: Option<String> = row.try_get("result_id")?;
            let target: Option<String> = row.try_get("target_id")?;
            // The item a decision left current: the candidate's result, or for
            // a noop the existing item that already held the fact.
            let item = result.or_else(|| (op == "noop").then(|| target.clone()).flatten());
            let predecessor = matches!(op.as_str(), "update" | "supersede")
                .then_some(target)
                .flatten();
            out.push(json!({
                "id": id,
                "op": op,
                "reason": reason_code(&reason),
                "created_at": formatted(at),
                "purpose": row.try_get::<String, _>("purpose")?,
                "memory_candidate_id": row.try_get::<Option<String>, _>("candidate_id")?,
                "candidate_status": row.try_get::<Option<String>, _>("candidate_status")?,
                "memory_item_id": item,
                "predecessor_memory_item_id": predecessor,
                "reflection": row.try_get::<bool, _>("reflection")?,
                "job_id": row.try_get::<Uuid, _>("job_id")?,
                "session_id": row.try_get::<Option<Uuid>, _>("session_id")?,
                "run_id": row.try_get::<Option<Uuid>, _>("run_id")?,
            }));
            last = Some(Cursor {
                snapshot,
                at,
                id,
                ordinal: 0,
            });
        }
        let mut echo = filters.echo();
        echo["op"] = json!(op);
        Ok(json!({
            "decisions": out,
            "next_cursor": if more { last.map(|c| c.encode()) } else { None },
            "snapshot_revision": micros(snapshot).to_string(),
            "filters": echo,
        }))
    }
}
