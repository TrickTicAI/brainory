//! Bounded automatic dispatch using previously admitted scopes, never synthetic
//! owner authority. Unconfigured model handlers do not create jobs or calls.
use super::*;
use crate::memory::store::items::Error as StoreError;
use crate::memory::{candidates::Candidate, feedback::Feedback, quality::Quality};
use sha2::{Digest, Sha256};

fn key(kind: &str, binding: Uuid, subject: &str) -> Uuid {
    let hash = Sha256::digest(format!("memory-learning.v1:{kind}:{binding}:{subject}"));
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&hash[..16]);
    Uuid::from_bytes(bytes)
}
/// An expired consolidation (alias `q`) is a missed save only while its capture
/// still holds admitted content. Erasure clears the handoff payload and marks
/// the source; exclusion or internal marking of any part of the session also
/// withdraws it. Such a capture is neither counted nor retained for recovery.
pub(in crate::memory) const CAPTURE_CONTENT_RETAINED: &str = "EXISTS (
    SELECT FROM memory_capture_handoffs h JOIN memory_capture_sources s ON s.id=h.source_id
    WHERE h.id=CASE WHEN q.subject ~* '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
                    THEN q.subject::uuid END
      AND h.payload IS NOT NULL AND NOT s.erased AND NOT s.excluded AND NOT s.internal
      AND NOT EXISTS (SELECT FROM memory_capture_sources o WHERE o.binding_id=s.binding_id
            AND o.session_id=s.session_id AND (o.erased OR o.excluded OR o.internal)))";

impl Worker {
    /// Run every 30 seconds alongside job runners. A final handoff queues its
    /// exact recall/item pairs atomically; restart recovery uses these same keys.
    pub async fn dispatch_learning(&self) -> Result<usize> {
        let saves = self.dispatch_saves().await?;
        Ok(saves + self.dispatch_background().await?)
    }
    pub(super) async fn dispatch_saves(&self) -> Result<usize> {
        if !self.enabled {
            return Err(Error::Unavailable);
        }
        let mut count = self.dispatch_queued(true).await?;
        // Settle proposals abandoned by this admission pass immediately.
        count += self.settle_unjudged().await?;
        if self.registry.get("memory.candidate_judge").is_ok() {
            // The original consolidation reference retains source authority,
            // workspace identity and credential generation. Re-admit at submit.
            let rows:Vec<(Value,i64,Value)>=sqlx::query_as("SELECT c.payload,c.revision,r.reference FROM memory_write_candidates c JOIN LATERAL (SELECT r.reference FROM memory_consolidation_runs r JOIN memory_consolidation_decisions d ON d.job_id=r.job_id WHERE d.candidate_id=c.id AND r.reference IS NOT NULL ORDER BY r.job_id LIMIT 1) r ON true WHERE c.payload IS NOT NULL AND NOT memory_background_limited(c.binding_id,'memory.candidate_judge') AND c.status IN ('pending','deferred') AND NOT c.owner_action_required AND c.created_at<=clock_timestamp()-interval '24 hours' AND c.payload#>>'{proposal,record,metadata,independent_quality,verdict}'='unsure' AND NOT EXISTS(SELECT 1 FROM memory_jobs j WHERE j.kind='memory.candidate_judge' AND j.binding_id=c.binding_id AND j.reference->'sources' @> jsonb_build_array(jsonb_build_object('family','candidates','id',c.id,'revision',c.revision))) ORDER BY c.created_at,c.id LIMIT 20")
                .fetch_all(&self.pool).await?;
            for (payload, revision, value) in rows {
                let c: Candidate = serde_json::from_value(payload)?;
                let mut r: Reference = serde_json::from_value(value)?;
                let Some(source) = c.proposal.sources.first() else {
                    continue;
                };
                r.sources = vec![SourceRef {
                    family: "candidates".into(),
                    id: c.id.clone(),
                    revision,
                    lineage: c.proposal.record.lineage_id,
                    incarnation: source.incarnation_id,
                }];
                let submission = Submission {
                    version: VERSION,
                    kind: "memory.candidate_judge".into(),
                    idempotency_key: key(
                        "candidate",
                        r.scope.binding_id,
                        &format!("{}:{revision}", c.id),
                    ),
                    reference: r,
                    payload: Value::Null,
                };
                match self.submit(submission).await {
                    Ok(_) => count += 1,
                    Err(
                        Error::Denied | Error::Conflict | Error::NotFound | Error::Backpressure,
                    ) => {}
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(count)
    }
    pub(super) async fn dispatch_background(&self) -> Result<usize> {
        if !self.enabled {
            return Err(Error::Unavailable);
        }
        self.expire_learning().await?;
        let mut count = 0;
        if self.usefulness_dispatch_enabled().await?
            && self.registry.get("memory.usefulness_judge").is_ok()
        {
            self.retry_usefulness().await?;
            // Expiry/erasure retires queue entries without reading their content.
            sqlx::query("WITH retired AS (SELECT q.handoff_id,q.receipt_id,q.item_id,CASE WHEN ca.expires_at<=clock_timestamp() OR original.expires_at<=clock_timestamp() THEN 'expired' ELSE 'source_unavailable' END reason FROM memory_feedback_judge_queue q JOIN memory_capture_handoffs h ON q.handoff_id=h.id JOIN memory_capture_admissions original ON original.id=h.admission_id JOIN memory_capture_admissions ca ON ca.id=coalesce(q.renewed_admission_id,h.admission_id) JOIN memory_capture_sources s ON s.id=h.source_id JOIN memory_item_store_state st ON st.binding_id=q.binding_id WHERE st.fixture_only=$1 AND q.state='pending' AND (h.payload IS NULL OR s.erased OR s.internal OR s.excluded OR ca.revoked OR ca.expires_at<=clock_timestamp() OR original.revoked OR original.expires_at<=clock_timestamp() OR EXISTS(SELECT 1 FROM memory_capture_sources other WHERE other.binding_id=s.binding_id AND other.session_id=s.session_id AND (other.erased OR other.excluded OR other.internal))) ORDER BY q.created_at,q.receipt_id,q.item_id LIMIT 50) UPDATE memory_feedback_judge_queue q SET state='settled',settlement_reason=r.reason FROM retired r WHERE q.handoff_id=r.handoff_id AND q.receipt_id=r.receipt_id AND q.item_id=r.item_id AND q.state='pending'")
                .bind(self.context.fixture()).execute(&self.pool).await?;
            let grants:Vec<(Value,Value,i64)>=sqlx::query_as("SELECT ca.scope,ca.fence,e.revision FROM memory_feedback_judge_queue q JOIN memory_capture_handoffs h ON h.id=q.handoff_id JOIN memory_capture_admissions ca ON ca.id=coalesce(q.renewed_admission_id,h.admission_id) JOIN memory_capture_sources s ON s.id=h.source_id JOIN memory_job_egress e ON e.binding_id=q.binding_id JOIN memory_item_store_state st ON st.binding_id=q.binding_id WHERE st.fixture_only=$1 AND st.restore_ready AND q.state='pending' AND NOT memory_background_limited(q.binding_id,'memory.usefulness_judge') AND q.available_at<=clock_timestamp() AND ca.expires_at>clock_timestamp() AND NOT ca.revoked AND h.payload IS NOT NULL AND NOT s.erased AND NOT s.excluded AND NOT s.internal AND NOT EXISTS(SELECT 1 FROM memory_capture_sources other WHERE other.binding_id=s.binding_id AND other.session_id=s.session_id AND (other.erased OR other.excluded OR other.internal)) AND e.model_allowed GROUP BY ca.scope,ca.fence,e.revision ORDER BY coalesce(min(q.dispatch_at),min(q.created_at)),min(q.created_at),min(q.receipt_id::text) LIMIT 4")
                .bind(self.context.fixture()).fetch_all(&self.pool).await?;
            let feedback = Feedback::new(self.store.clone());
            for (scope, fence, egress_revision) in grants {
                let reference = Reference {
                    scope: serde_json::from_value(scope)?,
                    fence: serde_json::from_value(fence)?,
                    egress_revision,
                    workspace_id: None,
                    observation_id: None,
                    purpose: Purpose::Learning,
                    sources: vec![],
                };
                sqlx::query("UPDATE memory_feedback_judge_queue q SET dispatch_at=clock_timestamp() FROM memory_capture_handoffs h,memory_capture_admissions ca WHERE q.handoff_id=h.id AND ca.id=coalesce(q.renewed_admission_id,h.admission_id) AND q.state='pending' AND ca.scope=$1 AND ca.fence=$2")
                    .bind(serde_json::json!(reference.scope)).bind(serde_json::json!(reference.fence)).execute(&self.pool).await?;
                match feedback.submit_pending(self, &reference).await {
                    Ok(n) => count += n,
                    Err(Error::Denied | Error::Conflict | Error::NotFound) => {
                        feedback
                            .renew_group(&reference.scope, &reference.fence)
                            .await?;
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        count += self.dispatch_daily_audits().await?;
        count += self.dispatch_queued(false).await?;

        count += self.archive_failed_midband().await?;
        Ok(count)
    }
    async fn usefulness_dispatch_enabled(&self) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let enabled = crate::memory::feedback::admit_automatic_grading(&mut tx).await?;
        if !enabled {
            sqlx::query("SELECT memory_settle_switched_off_grades($1)")
                .bind(self.context.fixture())
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(enabled)
    }

    /// A failed usefulness call supplies no label. Release its queue slot and
    /// use a new durable request key after backoff. Policy-cancelled queue work
    /// is re-admitted from its retained capture, never from a scrubbed job.
    /// Explicit user cancellation remains terminal; every source gate still runs.
    async fn retry_usefulness(&self) -> Result<()> {
        // Submission and queue attachment are separate transactions. If a fence
        // cancels the job between them, recover the terminal attempt by its
        // durable key before issuing another request (including explicit cancel).
        sqlx::query("WITH unattached AS (SELECT q.handoff_id,q.receipt_id,q.item_id,j.id FROM memory_feedback_judge_queue q JOIN memory_jobs j ON q.request_key=j.request_key AND q.binding_id=j.binding_id JOIN memory_item_store_state st ON st.binding_id=q.binding_id WHERE q.state='pending' AND st.fixture_only=$1 AND st.restore_ready AND j.kind='memory.usefulness_judge' AND j.state IN ('failed','cancelled') ORDER BY q.created_at,q.receipt_id,q.item_id LIMIT 50 FOR UPDATE OF q SKIP LOCKED) UPDATE memory_feedback_judge_queue q SET state='submitted',job_id=u.id FROM unattached u WHERE q.handoff_id=u.handoff_id AND q.receipt_id=u.receipt_id AND q.item_id=u.item_id AND q.state='pending'")
            .bind(self.context.fixture()).execute(&self.pool).await?;
        sqlx::query("WITH cancelled AS (SELECT q.handoff_id,q.receipt_id,q.item_id FROM memory_feedback_judge_queue q JOIN memory_jobs j ON j.id=q.job_id JOIN memory_item_store_state st ON st.binding_id=q.binding_id WHERE st.fixture_only=$1 AND q.state='submitted' AND j.state='cancelled' AND j.reason IS DISTINCT FROM 'policy' ORDER BY q.created_at,q.receipt_id,q.item_id LIMIT 50) UPDATE memory_feedback_judge_queue q SET state='settled',settlement_reason='denied' FROM cancelled c WHERE q.handoff_id=c.handoff_id AND q.receipt_id=c.receipt_id AND q.item_id=c.item_id AND q.state='submitted'")
            .bind(self.context.fixture()).execute(&self.pool).await?;
        sqlx::query("WITH failed AS (SELECT q.handoff_id,q.receipt_id,q.item_id,q.job_id,coalesce(j.state='cancelled',false) AS policy_cancelled FROM memory_feedback_judge_queue q JOIN memory_item_store_state st ON st.binding_id=q.binding_id LEFT JOIN memory_jobs j ON j.id=q.job_id WHERE st.fixture_only=$1 AND st.restore_ready AND q.state='submitted' AND (j.id IS NULL OR j.state='failed' OR (j.state='cancelled' AND j.reason='policy')) ORDER BY q.created_at,q.receipt_id,q.item_id LIMIT 50 FOR UPDATE OF q SKIP LOCKED), released AS (UPDATE memory_jobs j SET payload=NULL FROM failed f WHERE j.id=f.job_id AND j.state='failed') UPDATE memory_feedback_judge_queue q SET state='pending',job_id=NULL,request_key=NULL,attempts=q.attempts+1,available_at=clock_timestamp()+CASE WHEN f.policy_cancelled THEN interval '30 seconds' ELSE make_interval(secs=>least(43200,60*power(2,least(q.attempts+1,10)))::double precision) END FROM failed f WHERE q.handoff_id=f.handoff_id AND q.receipt_id=f.receipt_id AND q.item_id=f.item_id")
            .bind(self.context.fixture()).execute(&self.pool).await?;
        Ok(())
    }
    /// EX-14: a memory that went live on a midband vote and failed the daily
    /// promotion audit is archived, a retained successor the owner can set
    /// active again. It runs after the audit job, under the audit's own Scope
    /// and Fence, and is recorded on the audit so it runs once.
    async fn archive_failed_midband(&self) -> Result<usize> {
        let rows:Vec<(Uuid,Value,Value)>=sqlx::query_as("SELECT x.job_id,x.report->'failed_midband',j.reference FROM memory_promotion_audits x JOIN memory_jobs j ON j.id=x.job_id WHERE j.state='succeeded' AND j.reference IS NOT NULL AND x.report IS NOT NULL AND jsonb_array_length(coalesce(x.report->'failed_midband','[]'))>0 AND NOT x.report ? 'archived_midband' ORDER BY x.created_at,x.job_id LIMIT 4")
            .fetch_all(&self.pool).await?;
        let mut count = 0;
        for (job, failed, reference) in rows {
            let r: Reference = serde_json::from_value(reference)?;
            let ids: Vec<String> = serde_json::from_value(failed)?;
            let a = match self
                .store
                .access(&r.scope, &r.fence, "remember", true)
                .await
            {
                Ok(a) if a.learning().is_ok() => Some(a),
                Ok(_) | Err(StoreError::Denied | StoreError::Conflict) => None,
                Err(e) => return Err(e.into()),
            };
            let Some(mut a) = a else {
                // A changed grant or policy: recorded so it is not retried
                // forever; the item stays live and the audit report names it.
                sqlx::query("UPDATE memory_promotion_audits SET report=report||'{\"archived_midband\":[],\"archive_refused\":true}'::jsonb WHERE job_id=$1 AND report IS NOT NULL")
                    .bind(job).execute(&self.pool).await?;
                continue;
            };
            let mut archived = vec![];
            for id in &ids {
                let value:Option<Value>=sqlx::query_scalar("SELECT payload FROM memory_item_versions WHERE binding_id=$1 AND tenant_id=$2 AND id=$3 AND is_latest AND status='active' AND payload IS NOT NULL FOR UPDATE")
                    .bind(r.scope.binding_id).bind(r.scope.tenant_id).bind(id).fetch_optional(&mut *a.tx).await?;
                let Some(value) = value else { continue };
                let item: crate::memory::domain::Record = serde_json::from_value(value)?;
                if crate::memory::candidates::settle::midband(&item) {
                    processing::consolidation::write::archive(
                        &mut a.tx,
                        &r,
                        &item,
                        Some(serde_json::json!({"policy":crate::memory::candidates::settle::POLICY,"reason":"promotion_audit_failed","audit_job":job})),
                    )
                    .await?;
                    archived.push(item.id);
                }
            }
            if !archived.is_empty() {
                a.advance().await?;
            }
            sqlx::query("UPDATE memory_promotion_audits SET report=report||jsonb_build_object('archived_midband',$2::jsonb) WHERE job_id=$1 AND report IS NOT NULL")
                .bind(job).bind(serde_json::json!(archived)).execute(&mut *a.tx).await?;
            count += archived.len();
            a.commit().await?;
        }
        Ok(count)
    }
    /// EX-14: judge work that can no longer run leaves no proposal waiting
    /// for the owner. Expired (no judge applied for seven days) or refused (a
    /// changed grant or policy) work rejects its proposal with the reason; the
    /// owner can restore it from the review screen. EX-19: a failed judge call
    /// is no verdict, so its proposal stays pending and the judge is queued
    /// again after a backoff of 2 minutes doubling to 12 hours.
    async fn settle_unjudged(&self) -> Result<usize> {
        // A closed recovery budget is final. Let the normal abandoned-judge
        // settlement below handle the candidate once, preserving its review.
        sqlx::query("UPDATE memory_learning_queue q SET state='abandoned' FROM memory_capture_recovery_jobs r JOIN memory_jobs j ON j.id=r.job_id JOIN memory_item_store_state st ON st.binding_id=j.binding_id WHERE r.dispatch_refused AND j.state IN ('failed','cancelled') AND st.fixture_only=$1 AND q.job_id=r.job_id AND q.state='submitted' AND q.kind=$2 AND q.payload @> '{\"automatic_decision\":true}'")
            .bind(self.context.fixture()).bind(crate::memory::candidates::AGENT_WRITE_JUDGE).execute(&self.pool).await?;
        let retried=sqlx::query("WITH failed AS (SELECT q.id,q.job_id FROM memory_learning_queue q LEFT JOIN memory_jobs j ON j.id=q.job_id WHERE q.kind=$1 AND EXISTS(SELECT 1 FROM memory_item_store_state st WHERE st.binding_id=q.binding_id AND st.fixture_only=$2) AND q.payload @> '{\"automatic_decision\":true}' AND q.state='submitted' AND (j.id IS NULL OR j.state IN ('failed','cancelled')) AND EXISTS(SELECT 1 FROM memory_write_candidates c WHERE c.binding_id=q.binding_id AND c.id=q.subject AND c.payload IS NOT NULL AND c.status IN ('pending','deferred')) ORDER BY q.created_at,q.id LIMIT 50 FOR UPDATE OF q SKIP LOCKED), released AS (UPDATE memory_jobs j SET payload=NULL FROM failed f WHERE j.id=f.job_id AND j.state='failed') UPDATE memory_learning_queue q SET state='pending',job_id=NULL,attempts=q.attempts+1,available_at=clock_timestamp()+make_interval(secs=>least(43200,60*power(2,least(q.attempts+1,10)))::double precision),expires_at=greatest(q.expires_at,clock_timestamp()+interval '7 days'+make_interval(secs=>least(43200,60*power(2,least(q.attempts+1,10)))::double precision)) FROM failed f WHERE q.id=f.id")
            .bind(crate::memory::candidates::AGENT_WRITE_JUDGE).bind(self.context.fixture()).execute(&self.pool).await?;
        let rows:Vec<(String,Value,String)>=sqlx::query_as("SELECT q.subject,q.reference,CASE WHEN q.state='abandoned' AND q.payload->>'abandon_reason' IS DISTINCT FROM 'expired' THEN 'judge_admission_refused' ELSE 'judge_unavailable' END FROM memory_learning_queue q WHERE q.kind=$1 AND EXISTS(SELECT 1 FROM memory_item_store_state st WHERE st.binding_id=q.binding_id AND st.fixture_only=$2) AND q.payload @> '{\"automatic_decision\":true}' AND (q.state='abandoned' OR (q.state='pending' AND q.expires_at<=clock_timestamp())) AND EXISTS(SELECT 1 FROM memory_write_candidates c WHERE c.binding_id=q.binding_id AND c.id=q.subject AND c.payload IS NOT NULL AND c.status IN ('pending','deferred')) ORDER BY q.created_at,q.id LIMIT 50")
            .bind(crate::memory::candidates::AGENT_WRITE_JUDGE).bind(self.context.fixture()).fetch_all(&self.pool).await?;
        let mut count = retried.rows_affected() as usize;
        for (id, reference, reason) in rows {
            let r: Reference = serde_json::from_value(reference)?;
            let mut tx = self.pool.begin().await?;
            // EX-295: the project before the proposal, like every other writer. The other
            // way round a change of the same proposal was a deadlock that rejected it.
            sqlx::query(
                "SELECT binding_id FROM memory_item_store_state WHERE binding_id=$1 FOR UPDATE",
            )
            .bind(r.scope.binding_id)
            .execute(&mut *tx)
            .await?;
            // EX-171: a fact that only waited for its conflict check is
            // saved as first decided; the check never costs a fact.
            match processing::consolidation::judge::save_unchecked(&mut tx, &r, &id, &reason).await
            {
                Ok(true) => {
                    sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1").bind(r.scope.binding_id).execute(&mut *tx).await?;
                    tx.commit().await?;
                    count += 1;
                    continue;
                }
                Ok(false) => {}
                // A half-applied save is discarded; the proposal is rejected below.
                Err(_) => {
                    tx.rollback().await?;
                    tx = self.pool.begin().await?;
                    sqlx::query("SELECT binding_id FROM memory_item_store_state WHERE binding_id=$1 FOR UPDATE")
                        .bind(r.scope.binding_id).execute(&mut *tx).await?;
                }
            }
            let n=sqlx::query("UPDATE memory_write_candidates SET status='rejected',revision=revision+1 WHERE binding_id=$1 AND id=$2 AND EXISTS(SELECT 1 FROM memory_item_store_state st WHERE st.binding_id=$1 AND st.fixture_only=$3) AND payload IS NOT NULL AND status IN ('pending','deferred')")
                .bind(r.scope.binding_id).bind(&id).bind(self.context.fixture()).execute(&mut *tx).await?;
            if n.rows_affected() == 1 {
                sqlx::query("INSERT INTO memory_write_reviews(id,candidate_id,actor_id,action,payload) VALUES($1,$2,$3,'rejected',$4)")
                    .bind(Uuid::new_v4()).bind(&id).bind(r.scope.actor_id).bind(crate::memory::candidates::settle::rejection(&reason)).execute(&mut *tx).await?;
                sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1").bind(r.scope.binding_id).execute(&mut *tx).await?;
                count += 1;
            }
            tx.commit().await?;
        }
        Ok(count)
    }
    // Expiry does not require a registered handler, egress or a current grant.
    // Preserve the admitted reference and any automatic decision for settlement.
    async fn expire_learning(&self) -> Result<()> {
        sqlx::query(
            "WITH expired AS (
               SELECT q.id FROM memory_learning_queue q
               JOIN memory_item_store_state st USING(binding_id)
               WHERE st.fixture_only=$1 AND st.restore_ready AND q.state='pending'
                 AND q.expires_at<=now()
               ORDER BY q.expires_at,q.id LIMIT 100 FOR UPDATE OF q SKIP LOCKED
             )
             UPDATE memory_learning_queue q SET state='abandoned',
               payload=coalesce(nullif(q.payload,'null'::jsonb),'{}'::jsonb)
                   || jsonb_build_object('abandon_reason','expired','abandoned_at',now())
             FROM expired e WHERE q.id=e.id",
        )
        .bind(self.context.fixture())
        .execute(&self.pool)
        .await?;
        // Never purge pending work, unsettled saves or the only record of a
        // missed capture. A late sweep must leave time to inspect its result.
        // An erased, excluded or internal capture has nothing left to recover.
        sqlx::query(&format!(
            "DELETE FROM memory_learning_queue q USING memory_item_store_state st
             WHERE st.binding_id=q.binding_id AND st.fixture_only=$1 AND st.restore_ready
               AND q.state<>'pending' AND q.expires_at<now()-interval '30 days'
               AND NOT EXISTS (SELECT FROM memory_write_candidates c WHERE q.kind='memory.agent_write_judge'
                   AND c.binding_id=q.binding_id AND c.id=q.subject AND c.status IN ('pending','deferred'))
               AND (q.payload->>'abandon_reason' IS DISTINCT FROM 'expired' OR
                   ((q.payload->>'abandoned_at')::timestamptz<now()-interval '30 days'
                    AND (q.kind<>'memory.consolidate' OR NOT {CAPTURE_CONTENT_RETAINED} OR EXISTS (
                      SELECT FROM memory_jobs j WHERE j.binding_id=q.binding_id AND j.kind=q.kind
                        AND j.state='succeeded' AND j.reference->'sources' @> (q.reference->'sources')))))"))
            .bind(self.context.fixture()).execute(&self.pool).await?;
        Ok(())
    }

    /// EX-08: queued extraction and judge work, submitted under the Scope and
    /// Fence that admitted the write. Unregistered handlers, closed egress or an
    /// unassigned model leave rows pending until they expire; a refused
    /// admission (changed grant, policy or source) abandons the row.
    async fn dispatch_queued(&self, saves: bool) -> Result<usize> {
        let kinds: Vec<&str> = [
            "memory.consolidate",
            "memory.entities",
            crate::memory::candidates::AGENT_WRITE_JUDGE,
        ]
        .into_iter()
        .filter(|k| {
            self.registry.get(k).is_ok()
                && (*k == crate::memory::candidates::AGENT_WRITE_JUDGE) == saves
        })
        .collect();
        if kinds.is_empty() {
            return Ok(0);
        }
        // Only bindings whose owner applied the model this work starts with.
        let rows:Vec<(Uuid,String,Value,Value,i64,i32)>=sqlx::query_as("SELECT q.id,q.kind,q.reference,q.payload,e.revision,q.attempts FROM memory_learning_queue q JOIN memory_job_egress e USING(binding_id) WHERE q.state='pending' AND NOT memory_background_limited(q.binding_id,q.kind) AND q.kind=ANY($1) AND q.available_at<=clock_timestamp() AND q.expires_at>clock_timestamp() AND e.model_allowed AND EXISTS(SELECT 1 FROM memory_provider_assignments m WHERE m.binding_id=q.binding_id AND m.surface=CASE q.kind WHEN 'memory.consolidate' THEN 'memory.distill' WHEN 'memory.entities' THEN 'memory.distill' ELSE 'memory.distill_quality_judge' END AND m.active->>'state'='model') ORDER BY row_number() OVER(PARTITION BY q.binding_id ORDER BY q.available_at,q.id),q.available_at,q.id LIMIT 8")
            .bind(&kinds).fetch_all(&self.pool).await?;
        let mut count = 0;
        for (id, kind, reference, payload, egress_revision, attempts) in rows {
            let mut r: Reference = serde_json::from_value(reference)?;
            r.egress_revision = egress_revision;
            // Each retry of a failed judge is a new job; the first keeps its key.
            let subject = if attempts == 0 {
                id.to_string()
            } else {
                format!("{id}:{attempts}")
            };
            let submission = Submission {
                version: VERSION,
                idempotency_key: key(&kind, r.scope.binding_id, &subject),
                kind,
                reference: r,
                payload,
            };
            let (state, job) = match self.submit(submission).await {
                Ok(receipt) => {
                    count += 1;
                    ("submitted", Some(receipt.id))
                }
                Err(Error::Denied | Error::Conflict | Error::NotFound | Error::Invalid) => {
                    ("abandoned", None)
                }
                Err(Error::Backpressure) => continue,
                Err(e) => return Err(e),
            };
            sqlx::query("UPDATE memory_learning_queue SET state=$2,job_id=$3 WHERE id=$1 AND state='pending'")
                .bind(id).bind(state).bind(job).execute(&self.pool).await?;
        }
        Ok(count)
    }
}
/// Explicit model composition for a caller that already owns provider choices.
/// Registering handles grants no egress: the durable worker/provider gates still
/// require owner-configured assignments, budgets and exact policy revisions.
pub fn register(
    registry: &mut registry::Registry,
    store: ItemStore,
    primary: Arc<dyn crate::memory::ports::Model>,
    audit: Arc<dyn crate::memory::ports::Model>,
) -> Result<()> {
    crate::memory::candidates::resolution::Resolution::new(
        store.clone(),
        primary.clone(),
        audit.clone(),
    )?
    .register(registry)?;
    Feedback::new(store.clone()).register_judge(registry, primary)?;
    Quality::new(store).register_auditor(registry, audit)
}
