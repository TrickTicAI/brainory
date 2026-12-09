use super::*;
impl Quality {
    pub async fn configure(
        &self,
        s: &Scope,
        f: &Fence,
        enabled: bool,
        interval: i64,
    ) -> Result<Value> {
        if !(300..=604800).contains(&interval) {
            return Err(Error::Invalid);
        }
        let mut a = self
            .retrieval
            .store
            .access(s, f, "memory.manage_content", true)
            .await?;
        sqlx::query("INSERT INTO memory_quality_schedules(binding_id,scope,fence,enabled,interval_seconds) VALUES($1,$2,$3,$4,$5) ON CONFLICT(binding_id) DO UPDATE SET generation=memory_quality_schedules.generation+1,scope=excluded.scope,fence=excluded.fence,enabled=excluded.enabled,interval_seconds=excluded.interval_seconds,next_at=clock_timestamp(),last_state='pending'")
   .bind(s.binding_id).bind(json!(s)).bind(json!(f)).bind(enabled).bind(interval).execute(&mut *a.tx).await?;
        a.commit().await?;
        Ok(json!({"enabled":enabled,"interval_seconds":interval}))
    }
    pub async fn tick(&self, s: &Scope, f: &Fence) -> Result<Value> {
        self.evaluate(s, f, false).await
    }

    async fn evaluate(&self, s: &Scope, f: &Fence, scheduled: bool) -> Result<Value> {
        // Exact stored grants/fences are re-admitted by each leaf, never reconstructed
        // from owner labels. Disabled providers remain unavailable, not fake audits.
        self.retrieval
            .store
            .access(s, f, "memory.manage_content", true)
            .await?
            .commit()
            .await?;
        let learning = f.mode == memory_protocol::memory::Mode::Learn && !f.paused && !s.read_only;
        let backlog = if learning {
            self.retrieval.store.route_review_backlog(s, f).await?
        } else {
            json!({"reason":"Learning is paused or disabled; legacy proposals are retained."})
        };
        let mut report = self.live_eval(s, f).await?;
        let mut a = self
            .retrieval
            .store
            .access(s, f, "memory.manage_content", true)
            .await?;
        let now = OffsetDateTime::now_utc();
        let day = now.date();
        Self::persist_operational_alarms(&mut a, now).await?;
        sqlx::query("INSERT INTO memory_quality_runs(id,binding_id,kind,day,state,report) VALUES($1,$2,'live_v1',$3,$4,$5) ON CONFLICT(binding_id,kind,day) DO UPDATE SET state=excluded.state,report=excluded.report")
   .bind(Uuid::new_v4()).bind(s.binding_id).bind(day).bind(report["status"].as_str().unwrap_or("unavailable")).bind(&report).execute(&mut *a.tx).await?;
        let reason = if report["cases"].as_u64().unwrap_or(0) == 0 {
            Some("retrieval_no_data")
        } else if report["status"] == "partial" {
            Some("retrieval_partial")
        } else if report["status"] == "insufficient_cases" {
            Some("retrieval_insufficient_cases")
        } else if report["p_at_1"].as_f64().unwrap_or(0.0) < 0.5 {
            Some("retrieval_low_precision")
        } else {
            None
        };
        for code in [
            "retrieval_no_data",
            "retrieval_partial",
            "retrieval_insufficient_cases",
            "retrieval_low_precision",
        ] {
            sqlx::query("INSERT INTO memory_quality_alarms(binding_id,code,active) VALUES($1,$2,$3) ON CONFLICT(binding_id,code) DO UPDATE SET active=excluded.active,first_seen=CASE WHEN NOT memory_quality_alarms.active AND excluded.active THEN clock_timestamp() ELSE memory_quality_alarms.first_seen END,changed_at=CASE WHEN memory_quality_alarms.active<>excluded.active THEN clock_timestamp() ELSE memory_quality_alarms.changed_at END")
    .bind(s.binding_id).bind(code).bind(reason==Some(code)).execute(&mut *a.tx).await?;
        }
        sqlx::query("INSERT INTO memory_quality_runs(id,binding_id,kind,day,state,report) VALUES($1,$2,'pulse',$3,'completed',$4) ON CONFLICT(binding_id,kind,day) DO UPDATE SET state=excluded.state,report=excluded.report")
   .bind(Uuid::new_v4()).bind(s.binding_id).bind(day).bind(json!({"reason":reason,"review_routing":backlog})).execute(&mut *a.tx).await?;
        let daily = !scheduled || sqlx::query_scalar::<_, bool>(
            "SELECT memory_first_quality_activity($1,now()-interval '30 days',now()) IS NOT NULL",
        ).bind(s.binding_id).fetch_one(&mut *a.tx).await?;
        a.commit().await?;
        if f.mode == memory_protocol::memory::Mode::Learn && !f.paused && !s.read_only {
            let feedback = crate::memory::feedback::Feedback::new(self.retrieval.store.clone());
            feedback.maintain(s, f).await?;
            feedback.calibration(s, f, true).await?;
        }
        let midnight = day.with_time(time::Time::MIDNIGHT).assume_utc();
        if daily {
            self.causal_ab_day(s, f, midnight).await?;
            self.snapshot_day(s, f, midnight).await?;
        }
        // Preserve existing benchmark history in evaluation responses.
        let benchmarks = self.benchmarks(s, f).await?;
        report["benchmark"] = if benchmarks["latest"].is_null() {
            json!({"status":"no_benchmark_run","reason":benchmarks["reason"]})
        } else {
            benchmarks["latest"].clone()
        };
        Ok(report)
    }
    /// Bounded schedule sweep with a durable lease. Expired credentials block a
    /// schedule until it is explicitly refreshed by its owner.
    pub async fn run_due(
        context: &crate::memory::runtime_authority::RuntimeAuthority,
    ) -> Result<usize> {
        if !context.enabled() {
            return Err(Error::Unavailable);
        }
        let pool = context.pool();
        let causal_count = Self::run_causal_ab_due(context).await?;
        let mut tx = pool.begin().await?;
        let rows:Vec<(Uuid,Value,Value,i64)>=sqlx::query_as("UPDATE memory_quality_schedules q SET generation=generation+1,next_at=clock_timestamp()+interval '5 minutes',last_state='running' WHERE binding_id IN (SELECT pending.binding_id FROM memory_quality_schedules pending JOIN memory_item_store_state state ON state.binding_id=pending.binding_id WHERE state.fixture_only=$1 AND state.restore_ready AND pending.enabled AND pending.next_at<=clock_timestamp() ORDER BY pending.next_at,pending.binding_id LIMIT 4 FOR UPDATE OF pending SKIP LOCKED) RETURNING binding_id,scope,fence,generation")
   .bind(context.fixture()).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        let count = rows.len();
        for (binding, scope, fence, generation) in rows {
            let s: Scope = serde_json::from_value(scope)?;
            let f: Fence = serde_json::from_value(fence)?;
            let result = Self::new(context.store()).evaluate(&s, &f, true).await;
            sqlx::query("UPDATE memory_quality_schedules SET next_at=clock_timestamp()+interval_seconds*interval '1 second',last_state=$2 WHERE binding_id=$1 AND generation=$3")
    .bind(binding).bind(if result.is_ok(){"completed"}else{"blocked_policy_or_unavailable"}).bind(generation).execute(pool).await?;
        }
        Ok(count + causal_count)
    }
}

pub(super) async fn alarm(
    tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
    binding: Uuid,
    code: &str,
    active: bool,
) -> Result<()> {
    sqlx::query("INSERT INTO memory_quality_alarms(binding_id,code,active) VALUES($1,$2,$3) ON CONFLICT(binding_id,code) DO UPDATE SET active=excluded.active,first_seen=CASE WHEN NOT memory_quality_alarms.active AND excluded.active THEN clock_timestamp() ELSE memory_quality_alarms.first_seen END,changed_at=CASE WHEN memory_quality_alarms.active<>excluded.active THEN clock_timestamp() ELSE memory_quality_alarms.changed_at END")
        .bind(binding).bind(code).bind(active).execute(&mut **tx).await?;
    Ok(())
}
