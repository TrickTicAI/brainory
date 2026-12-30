use super::*;
impl Quality {
    pub(super) async fn judge_queue(a: &mut Access) -> Result<Value> {
        let mut value: Value = sqlx::query_scalar(include_str!("judge_queue.sql"))
            .bind(a.scope.binding_id)
            .fetch_one(&mut *a.tx)
            .await?;
        value["background"] = Self::background_status(&mut a.tx, a.scope.binding_id).await?;
        let now = OffsetDateTime::now_utc();
        let mut days = Vec::new();
        for offset in 0..7 {
            let from = (now - time::Duration::days(offset))
                .date()
                .with_time(time::Time::MIDNIGHT)
                .assume_utc();
            let to = (from + time::Duration::days(1)).min(now);
            let day: Value = sqlx::query_scalar(include_str!("grade_lifecycle.sql"))
                .bind(a.scope.binding_id)
                .bind(from)
                .bind(to)
                .bind(&a.scope.sensitivities)
                .fetch_one(&mut *a.tx)
                .await?;
            days.push(day);
        }
        value["daily_grades"] = json!(days);
        Ok(value)
    }
    pub(in crate::memory) async fn background_status(
        tx: &mut AlarmTx,
        binding: Uuid,
    ) -> Result<Value> {
        Ok(sqlx::query_scalar(include_str!("background_status.sql"))
            .bind(binding)
            .fetch_one(&mut **tx)
            .await?)
    }
    /// The raw figures of one binding. PostgreSQL's cost estimate for this query
    /// asks for machine code, which took longer to build than the time limit
    /// allows, on every call. The setting ends with the transaction.
    pub(super) async fn read_inputs(
        tx: &mut AlarmTx,
        binding: Uuid,
        from: OffsetDateTime,
        to: OffsetDateTime,
    ) -> Result<Value> {
        sqlx::query("SET LOCAL jit=off").execute(&mut **tx).await?;
        Ok(sqlx::query_scalar(include_str!("inputs.sql"))
            .bind(binding)
            .bind(from)
            .bind(to)
            .fetch_one(&mut **tx)
            .await?)
    }
    pub(super) async fn inputs(
        tx: &mut AlarmTx,
        binding: Uuid,
        to: OffsetDateTime,
    ) -> Result<Value> {
        let from = if to.time() == time::Time::MIDNIGHT {
            to - time::Duration::days(1)
        } else {
            to.date().with_time(time::Time::MIDNIGHT).assume_utc()
        };
        let mut value = Self::read_inputs(tx, binding, from, to).await?;
        value["lookup_reliability"] = Self::reliability(tx, binding, from, to).await?;
        value["automatic_health"] = Self::automatic_health(tx, binding, to).await?;
        let checks = super::improvement::checks(&value);
        value["improvement"] = Value::Object(
            checks
                .as_object()
                .unwrap()
                .iter()
                .map(|(key, check)| (key.clone(), check["pass"].clone()))
                .collect(),
        );
        Ok(value)
    }
    pub async fn scorecard(&self, s: &Scope, f: &Fence, days: i64) -> Result<Value> {
        if !(1..=366).contains(&days) {
            return Err(Error::Invalid);
        }
        let mut a = self
            .retrieval
            .store
            .access(s, f, "memory.inspect", false)
            .await?;
        let now = OffsetDateTime::now_utc();
        let mut rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('day',day,'definitions_version',definitions_version,'source',source,'inputs',inputs,'scores',scores) FROM memory_scorecards WHERE binding_id=$1 AND day>=(now() AT TIME ZONE 'UTC')::date-$2::int AND day<(now() AT TIME ZONE 'UTC')::date ORDER BY day DESC")
   .bind(s.binding_id).bind(days.max(30) as i32).fetch_all(&mut *a.tx).await?;
        for row in &mut rows {
            if row["scores"]["improvement_checks"].is_null() {
                row["scores"]["improvement_checks"] = super::improvement::checks(&row["inputs"]);
            }
        }
        let mut today = Self::inputs(&mut a.tx, s.binding_id, now).await?;
        // Current queue state cannot reconstruct a historical backlog. Publish
        // only on today's partial scorecard, never retroactively in daily scores.
        today["judge_queue"] = Self::judge_queue(&mut a).await?;
        let mut rolling = serde_json::Map::new();
        for window in [1, 7, 30] {
            let start = (now - time::Duration::days(window)).date().to_string();
            let mut means = serde_json::Map::new();
            for key in ["triggering", "results", "improvement", "overall"] {
                let values: Vec<f64> = rows
                    .iter()
                    .filter(|r| r["day"].as_str().is_some_and(|v| v >= start.as_str()))
                    .filter(|r| r["definitions_version"] == scorecard::DEFINITIONS_VERSION)
                    .filter_map(|r| r["scores"][key].as_f64())
                    .collect();
                means.insert(key.into(),json!({"value":(!values.is_empty()).then(||values.iter().sum::<f64>()/values.len() as f64),"sample_days":values.len()}));
            }
            rolling.insert(window.to_string(), json!(means));
        }
        let start = (now - time::Duration::days(days)).date().to_string();
        let series: Vec<Value> = rows
            .into_iter()
            .filter(|r| r["day"].as_str().is_some_and(|v| v >= start.as_str()))
            .collect();
        a.commit().await?;
        Ok(
            json!({"definitions_version":scorecard::DEFINITIONS_VERSION,"target":9,"series":series,"today":{"partial":true,"scores":scorecard::scores(&today),"inputs":today},"rolling_method":"mean_of_daily_scores","rolling":rolling}),
        )
    }
    pub async fn snapshot_day(&self, s: &Scope, f: &Fence, to: OffsetDateTime) -> Result<Value> {
        if to.time() != time::Time::MIDNIGHT || to > OffsetDateTime::now_utc() {
            return Err(Error::Invalid);
        }
        let mut a = self
            .retrieval
            .store
            .access(s, f, "memory.manage_content", true)
            .await?;
        let registered: OffsetDateTime =
            sqlx::query_scalar("SELECT registered_at FROM memory_facade_bindings WHERE id=$1")
                .bind(s.binding_id)
                .fetch_one(&mut *a.tx)
                .await?;
        if registered >= to {
            a.commit().await?;
            return Ok(json!({"status":"before_registration"}));
        }
        a.commit().await?;
        // Saves of this project wait for the row that access holds.
        let mut read = self.retrieval.store.context().pool().begin().await?;
        let inputs = Self::inputs(&mut read, s.binding_id, to).await?;
        read.rollback().await?;
        let mut a = self
            .retrieval
            .store
            .access(s, f, "memory.manage_content", true)
            .await?;
        let scores = scorecard::scores(&inputs);
        sqlx::query("INSERT INTO memory_scorecards(binding_id,day,definitions_version,source,inputs,scores) VALUES($1,$2,$3,'computed',$4,$5) ON CONFLICT DO NOTHING")
   .bind(s.binding_id).bind((to-time::Duration::days(1)).date()).bind(scorecard::DEFINITIONS_VERSION).bind(inputs).bind(scores).execute(&mut *a.tx).await?;
        let saved: Value = sqlx::query_scalar(
            "SELECT scores FROM memory_scorecards WHERE binding_id=$1 AND day=$2",
        )
        .bind(s.binding_id)
        .bind((to - time::Duration::days(1)).date())
        .fetch_one(&mut *a.tx)
        .await?;
        report::save_daily(&mut a, to).await?;
        a.commit().await?;
        Ok(saved)
    }
}
