//! Fair bounded audit dispatch for every enabled daily quality schedule.
use super::*;
use sha2::{Digest, Sha256};
fn key(kind: &str, binding: Uuid, subject: &str) -> Uuid {
    let hash = Sha256::digest(format!("memory-learning.v1:{kind}:{binding}:{subject}"));
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&hash[..16]);
    Uuid::from_bytes(bytes)
}
impl Worker {
    pub(super) async fn dispatch_daily_audits(&self) -> Result<usize> {
        if !self.enabled {
            return Err(Error::Unavailable);
        }
        sqlx::query(include_str!("reconcile_audits.sql"))
            .bind(self.context.fixture())
            .execute(&self.pool)
            .await?;
        // Mark every attempt, including no data / disabled models. Such a binding
        // cannot occupy the first four slots on every sweep and starve the rest.
        let rows: Vec<(Value,Value,Option<i64>,Option<bool>)> = sqlx::query_as(
            "SELECT q.scope,q.fence,e.revision,e.model_allowed FROM memory_quality_schedules q \
             JOIN memory_item_store_state st USING(binding_id) LEFT JOIN memory_job_egress e USING(binding_id) \
             WHERE q.enabled AND NOT memory_background_limited(q.binding_id,'memory.auto_promotion_audit') AND q.last_state<>'blocked_policy_or_unavailable' AND st.fixture_only=$1 AND st.restore_ready \
             AND NOT EXISTS(SELECT 1 FROM memory_quality_runs r WHERE r.binding_id=q.binding_id AND r.kind='promotion_audit' AND r.day=(now() AT TIME ZONE 'UTC')::date) \
             ORDER BY q.binding_id LIMIT 4")
            .bind(self.context.fixture()).fetch_all(&self.pool).await?;
        let mut count = 0;
        for (scope, fence, revision, allowed) in rows {
            let r = Reference {
                scope: serde_json::from_value(scope)?,
                fence: serde_json::from_value(fence)?,
                egress_revision: revision.unwrap_or(0),
                workspace_id: None,
                observation_id: None,
                purpose: Purpose::Learning,
                sources: vec![],
            };
            // Re-admit the stored grant even for a no-work report.
            let a = match self
                .store
                .access(&r.scope, &r.fence, "memory.manage_content", true)
                .await
            {
                Ok(a) => a,
                Err(
                    crate::memory::store::items::Error::Denied
                    | crate::memory::store::items::Error::Conflict,
                ) => {
                    sqlx::query("UPDATE memory_quality_schedules SET last_state='blocked_policy_or_unavailable' WHERE binding_id=$1 AND scope=$2 AND fence=$3")
                        .bind(r.scope.binding_id).bind(serde_json::json!(r.scope)).bind(serde_json::json!(r.fence)).execute(&self.pool).await?;
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            a.commit().await?;
            let (state, reason) = if r.fence.mode != Mode::Learn
                || r.fence.paused
                || r.scope.read_only
            {
                (
                    "unavailable",
                    "Learning is paused or disabled for this schedule.",
                )
            } else if self.registry.get("memory.auto_promotion_audit").is_err() {
                (
                    "unavailable",
                    "The independent promotion audit handler is not configured.",
                )
            } else if allowed != Some(true) {
                (
                    "unavailable",
                    "Model egress is not enabled for this project.",
                )
            } else {
                match self.submit_audit(r.clone()).await {
                    Ok(0)=>("insufficient_data","No eligible active automatically promoted memories with source evidence are available to audit."),
                    Ok(n)=>{count+=n;("queued","Today's independent promotion audit is queued; completion is still required.")},
                    Err(Error::Denied|Error::Conflict|Error::NotFound|Error::Invalid)=>("unavailable","The stored grant, source, assignment or policy refused promotion audit admission."),
                    Err(Error::Backpressure)=>continue,
                    Err(e)=>return Err(e),
                }
            };
            sqlx::query("INSERT INTO memory_quality_runs(id,binding_id,kind,day,state,report) VALUES($1,$2,'promotion_audit',(now() AT TIME ZONE 'UTC')::date,$3,$4) ON CONFLICT(binding_id,kind,day) DO NOTHING")
                .bind(Uuid::new_v4()).bind(r.scope.binding_id).bind(state).bind(serde_json::json!({"reason":reason})).execute(&self.pool).await?;
        }
        Ok(count)
    }
    pub(super) async fn submit_audit(&self, mut r: Reference) -> Result<usize> {
        let mut a = self
            .store
            .access(&r.scope, &r.fence, "remember", false)
            .await?;
        a.learning()?;
        // EX-14: memories that went live on a midband vote are rechecked
        // first, in project or global memory.
        let ids = crate::memory::quality::audit_status::candidates(
            &mut a.tx,
            r.scope.binding_id,
            &r.scope.sensitivities,
        )
        .await?;
        for (id, _) in ids {
            let row = a.stored(&id).await?;
            let v = a.hydrate(row).await?;
            if v.record.requires_owner() {
                continue;
            }
            if let Some(s) = v.sources.first() {
                r.sources.push(SourceRef {
                    family: "items".into(),
                    id,
                    revision: v.record.revision,
                    lineage: v.record.lineage_id,
                    incarnation: s.incarnation_id,
                });
            }
        }
        a.commit().await?;
        if r.sources.is_empty() {
            return Ok(0);
        }
        let subject = OffsetDateTime::now_utc().date().to_string();
        self.submit(Submission {
            version: VERSION,
            kind: "memory.auto_promotion_audit".into(),
            idempotency_key: key("audit", r.scope.binding_id, &subject),
            reference: r,
            payload: Value::Null,
        })
        .await?;
        Ok(1)
    }
}
