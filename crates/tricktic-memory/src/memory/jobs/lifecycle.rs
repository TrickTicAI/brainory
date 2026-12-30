use super::*;
use admission::{receipt, submission};
use registry::Failure;
impl Worker {
    /// Claims at most one job. Expiry burns an attempt and applies backoff; it
    /// never lets an expired generation publish effects or renew itself.
    pub async fn claim(&self) -> Result<Option<Claim>> {
        self.sweep_when_due().await?;
        // Bounded maintenance before selection. These rows need no content read.
        // A crashed generation waits at most 30s for lease expiry and 30s
        // for backoff, including later attempts, below the 120s recovery bound.
        sqlx::query("UPDATE memory_jobs SET state=CASE WHEN attempts>=max_attempts THEN 'failed' ELSE 'queued' END,reason=CASE WHEN attempts>=max_attempts THEN 'retry_exhausted' ELSE 'timeout' END,lease=NULL,lease_until=NULL,available_at=clock_timestamp()+make_interval(secs=>least(30,power(2,least(attempts,8)))::double precision) WHERE id IN (SELECT id FROM memory_jobs WHERE state='running' AND lease_until<=clock_timestamp() ORDER BY lease_until LIMIT 32 FOR UPDATE SKIP LOCKED)").execute(&self.pool).await?;
        let rows=sqlx::query("SELECT * FROM memory_jobs WHERE state='queued' AND available_at<=clock_timestamp() AND (kind<>'memory.usefulness_judge' OR (SELECT enabled FROM memory_usefulness_grading WHERE singleton)) AND NOT memory_background_limited(binding_id,kind,checkpoint,id) ORDER BY CASE WHEN kind='memory.usefulness_judge' AND created_at<clock_timestamp()-interval '1 hour' AND NOT EXISTS(SELECT 1 FROM memory_jobs active WHERE active.kind='memory.usefulness_judge' AND active.state='running' AND active.lease_until>clock_timestamp()) THEN 0 WHEN kind IN ('memory.agent_write_judge','memory.candidate_judge') THEN 1 ELSE 2 END,row_number() OVER(PARTITION BY binding_id ORDER BY available_at,id),available_at,id LIMIT 16").fetch_all(&self.pool).await?;
        for row in rows {
            let id: Uuid = row.try_get("id")?;
            let s = match submission(&row) {
                Ok(s) => s,
                Err(_) => {
                    self.quarantine(id, "version").await?;
                    continue;
                }
            };
            let mut a = match self.gate(&s).await {
                Ok(a) => a,
                Err(e) => {
                    match e.failure() {
                        Failure::Cancelled => self.invalidate(id, "policy").await?,
                        Failure::Permanent => self.quarantine(id, "version").await?,
                        Failure::Unavailable => self.quarantine(id, "unavailable").await?,
                        _ => {
                            // No claim was issued. Preserve payload/reference and
                            // delay this queued job without hiding a policy denial.
                            sqlx::query("UPDATE memory_jobs SET state=CASE WHEN attempts+1>=max_attempts THEN 'failed' ELSE 'queued' END,reason=CASE WHEN attempts+1>=max_attempts THEN 'retry_exhausted' ELSE 'transient' END,attempts=attempts+1,available_at=clock_timestamp()+make_interval(secs=>least(300,power(2,least(attempts+1,8)))::double precision) WHERE id=$1 AND state='queued' AND available_at<=clock_timestamp()")
                                .bind(id).execute(&self.pool).await?;
                        }
                    }
                    continue;
                }
            };
            let limit: i32 = sqlx::query_scalar(
                "SELECT concurrency FROM memory_job_limits WHERE singleton FOR UPDATE",
            )
            .fetch_one(&mut *a.tx)
            .await?;
            let active:i64=sqlx::query_scalar("SELECT count(*) FROM memory_jobs WHERE state='running' AND lease_until>clock_timestamp()").fetch_one(&mut *a.tx).await?;
            if active >= i64::from(limit) {
                return Ok(None);
            }
            let token = Uuid::new_v4();
            let r=sqlx::query("UPDATE memory_jobs SET state='running',reason=NULL,lease=$2,lease_until=clock_timestamp()+make_interval(secs=>$3),attempts=attempts+1 WHERE id=$1 AND state='queued' AND available_at<=clock_timestamp() AND attempts<max_attempts RETURNING attempts,checkpoint")
                .bind(id).bind(token).bind(self.lease.as_secs_f64()).fetch_optional(&mut *a.tx).await?;
            if let Some(r) = r {
                let c = Claim {
                    id,
                    token,
                    checkpoint: r.try_get("checkpoint")?,
                    attempt: r.try_get("attempts")?,
                    submission: s,
                };
                a.commit().await?;
                return Ok(Some(c));
            }
        }
        Ok(None)
    }
    /// The cleanup only removes what no job can use any more: every claim checks
    /// its own grant, so a minute's delay lets nothing run. A failed cleanup is
    /// due again at once.
    async fn sweep_when_due(&self) -> Result<()> {
        let last = *self.swept.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|at| at.elapsed() < SWEEP_EVERY) {
            return Ok(());
        }
        self.sweep().await?;
        *self.swept.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
        Ok(())
    }
    pub async fn sweep(&self) -> Result<()> {
        if !self.enabled {
            return Err(Error::Unavailable);
        }
        // Expiry and global security-generation revocation do not update grant
        // rows. Scrub a bounded batch even if every affected job already failed.
        sqlx::query("UPDATE memory_jobs j SET state='cancelled',reason='policy',payload=NULL,reference=NULL,request_mac=NULL,lease=NULL,lease_until=NULL WHERE j.id IN (SELECT q.id FROM memory_jobs q WHERE q.payload IS NOT NULL AND NOT EXISTS(SELECT 1 FROM memory_facade_grants g WHERE g.binding_id=q.binding_id AND g.actor_id=q.actor_id AND g.revoked_at IS NULL AND g.expires_at>clock_timestamp() AND security_authority_current(g.security_generation)) ORDER BY q.id LIMIT 32)").execute(&self.pool).await?;
        sqlx::query("DELETE FROM memory_job_events WHERE event_id IN (SELECT event_id FROM memory_job_events WHERE created_at<clock_timestamp()-interval '30 days' LIMIT 200)").execute(&self.pool).await?;
        Ok(())
    }
    async fn quarantine(&self, id: Uuid, reason: &str) -> Result<()> {
        // Deployment/format gaps are failures, not permission to discard source
        // data. Policy/erasure still scrubs these bounded retained payloads.
        sqlx::query("UPDATE memory_jobs SET state='failed',reason=$2,lease=NULL,lease_until=NULL WHERE id=$1 AND state='queued'").bind(id).bind(reason).execute(&self.pool).await?;
        Ok(())
    }
    pub(super) async fn invalidate(&self, id: Uuid, reason: &str) -> Result<()> {
        sqlx::query("UPDATE memory_jobs SET state='cancelled',reason=$2,payload=NULL,reference=NULL,request_mac=NULL,lease=NULL,lease_until=NULL WHERE id=$1 AND state IN ('queued','running','failed')")
            .bind(id).bind(reason).execute(&self.pool).await?;
        Ok(())
    }
    pub async fn status(&self, scope: &Scope, fence: &Fence, id: Uuid) -> Result<Receipt> {
        let mut a = self
            .store
            .access(scope, fence, "memory.inspect", false)
            .await?;
        let r = receipt(&mut a, id).await?;
        a.commit().await?;
        Ok(r)
    }
    pub async fn cancel(
        &self,
        scope: &Scope,
        fence: &Fence,
        id: Uuid,
        revision: i64,
    ) -> Result<Receipt> {
        let mut a = self
            .store
            .access(scope, fence, "memory.inspect", false)
            .await?;
        let r = receipt(&mut a, id).await?;
        if r.state == "cancelled" {
            a.commit().await?;
            return Ok(r);
        }
        if r.revision != revision || r.state == "succeeded" {
            return Err(Error::Conflict);
        }
        // Cancellation only reduces effects and works after original eligibility
        // is lost. It never grants permission to retry or publish.
        sqlx::query("UPDATE memory_jobs SET state='cancelled',reason='cancelled',payload=NULL,reference=NULL,request_mac=NULL,lease=NULL,lease_until=NULL WHERE id=$1").bind(id).execute(&mut *a.tx).await?;
        let r = receipt(&mut a, id).await?;
        a.commit().await?;
        Ok(r)
    }
    pub async fn retry(
        &self,
        scope: &Scope,
        fence: &Fence,
        id: Uuid,
        revision: i64,
    ) -> Result<Receipt> {
        let row =
            sqlx::query("SELECT * FROM memory_jobs WHERE id=$1 AND binding_id=$2 AND actor_id=$3")
                .bind(id)
                .bind(scope.binding_id)
                .bind(scope.actor_id)
                .fetch_optional(&self.pool)
                .await?
                .ok_or(Error::NotFound)?;
        if row.try_get::<String, _>("state")? != "failed" {
            return Err(Error::Conflict);
        }
        let s = submission(&row)?;
        if &s.reference.scope != scope || &s.reference.fence != fence {
            return Err(Error::Denied);
        }
        let mut a = self.gate(&s).await?;
        let result=sqlx::query("UPDATE memory_jobs SET state='queued',reason=NULL,attempts=0,available_at=clock_timestamp() WHERE id=$1 AND revision=$2 AND state='failed' AND reason IN ('retry_exhausted','transient','timeout','unavailable')")
            .bind(id).bind(revision).execute(&mut *a.tx).await?;
        if result.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
        let r = receipt(&mut a, id).await?;
        a.commit().await?;
        Ok(r)
    }
    /// Records the outcome of a claim that did not commit. The claim token is
    /// the fence, not the lease deadline: a worker whose lease ran out still
    /// owns the job until the sweep in `claim` clears the token, and a failure
    /// only reduces effects. So a late failure is recorded with its real
    /// reason (an uncertain outcome stays terminal instead of becoming a
    /// retried `timeout`), and it changes nothing once the job was reclaimed.
    /// Publishing and renewing still require an unexpired lease.
    pub(super) async fn fail(&self, c: &Claim, f: Failure) -> Result<()> {
        if matches!(f, Failure::Cancelled) {
            return self.invalidate(c.id, "policy").await;
        }
        if matches!(f, Failure::Quota | Failure::ProviderOutage) {
            // A confirmed limit refusal is not a consumed work attempt. Keep
            // prior checkpoints; only this refused effect gets a new identity.
            let mut tx = self.pool.begin().await?;
            let changed = sqlx::query("UPDATE memory_jobs SET state='queued',reason=$3,attempts=greatest(0,attempts-1),lease=NULL,lease_until=NULL,available_at=clock_timestamp()+CASE WHEN EXISTS(SELECT 1 FROM memory_generation_backups f JOIN memory_facade_bindings b ON b.account_id=f.tenant_id JOIN memory_provider_assignments m ON m.binding_id=b.id AND m.surface=f.surface WHERE b.id=memory_jobs.binding_id AND f.surface=memory_background_surface(memory_jobs.kind,memory_jobs.checkpoint,memory_jobs.id) AND f.enabled AND f.primary_model=m.active->'selection' AND memory_generation_paused(b.account_id,f.primary_model) AND NOT memory_generation_paused(b.account_id,f.backup_model)) THEN interval '5 seconds' ELSE interval '60 seconds' END WHERE id=$1 AND lease=$2 AND state='running'")
                .bind(c.id).bind(c.token).bind(if matches!(f, Failure::Quota) { "quota" } else { "provider_outage" }).execute(&mut *tx).await?;
            if changed.rows_affected() == 1 {
                sqlx::query("UPDATE memory_job_effects SET effect_id=gen_random_uuid() WHERE job_id=$1 AND checkpoint=$2 AND state='dispatching'")
                    .bind(c.id).bind(c.checkpoint).execute(&mut *tx).await?;
            }
            tx.commit().await?;
            return Ok(());
        }
        if matches!(f, Failure::Unavailable)
            && c.submission.kind == "memory.consolidate"
            && c.submission
                .reference
                .sources
                .iter()
                .any(|s| s.family == "capture")
        {
            // Retry the same session part at the same checkpoint. Only a
            // definitively failed provider receipt may get a fresh effect ID.
            // Successful or uncertain effects retain their replay identity.
            let mut tx = self.pool.begin().await?;
            let queued = sqlx::query_scalar::<_, bool>(
                "UPDATE memory_jobs SET state=CASE WHEN attempts<max_attempts THEN 'queued' ELSE 'failed' END,
                 reason='unavailable',lease=NULL,lease_until=NULL,
                 available_at=clock_timestamp()+make_interval(secs=>least(300,30*power(2,least(attempts,4)))::double precision)
                 WHERE id=$1 AND lease=$2 AND state='running' RETURNING state='queued'",
            )
            .bind(c.id)
            .bind(c.token)
            .fetch_optional(&mut *tx)
            .await?;
            if queued == Some(true) {
                sqlx::query(
                    "UPDATE memory_job_effects e SET effect_id=gen_random_uuid()
                     FROM memory_provider_usage u WHERE e.job_id=$1 AND e.checkpoint=$2
                       AND e.state='dispatching' AND u.id=e.effect_id AND u.state='failed'
                       AND u.failure->>'class'='unavailable'",
                )
                .bind(c.id)
                .bind(c.checkpoint)
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
            return Ok(());
        }
        if matches!(f, Failure::Uncertain | Failure::InvalidOutput)
            && c.submission.kind == "memory.consolidate"
            && c.submission
                .reference
                .sources
                .iter()
                .any(|s| s.family == "capture")
        {
            // EX-228: a session part whose model call has no usable receipt
            // (cut off in flight, or its answer is no longer kept) is not lost.
            // A model call only costs a call; the dropped CLI process is
            // killed, so a new call cannot run beside it. The old receipt is
            // closed as interrupted, this checkpoint gets a new effect, and
            // the job retries within its attempts. The last attempt stays
            // terminal and keeps the Health alarm for the unresolved part.
            // An answer that failed the reply check is retried the same way:
            // its receipt would otherwise replay the same failure.
            let reason = if matches!(f, Failure::Uncertain) {
                "outcome_unknown"
            } else {
                "invalid_output"
            };
            let mut tx = self.pool.begin().await?;
            let queued = sqlx::query_scalar::<_, bool>(
                "UPDATE memory_jobs SET state=CASE WHEN attempts<max_attempts THEN 'queued' ELSE 'failed' END,
                 reason=$3,lease=NULL,lease_until=NULL,
                 available_at=clock_timestamp()+make_interval(secs=>least(300,30*power(2,least(attempts,4)))::double precision)
                 WHERE id=$1 AND lease=$2 AND state='running' RETURNING state='queued'",
            )
            .bind(c.id)
            .bind(c.token)
            .bind(reason)
            .fetch_optional(&mut *tx)
            .await?;
            if queued == Some(true) {
                sqlx::query(
                    "UPDATE memory_provider_usage u SET state='failed',
                       failure=coalesce(u.failure,'{\"class\":\"interrupted\",\"subtype\":\"retried\"}'::jsonb),
                       finished_at=clock_timestamp()
                     FROM memory_job_effects e WHERE e.job_id=$1 AND e.checkpoint=$2
                       AND e.state='dispatching' AND u.id=e.effect_id AND u.state IN ('reserved','dispatched')",
                )
                .bind(c.id)
                .bind(c.checkpoint)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "UPDATE memory_job_effects SET effect_id=gen_random_uuid()
                     WHERE job_id=$1 AND checkpoint=$2 AND state='dispatching'",
                )
                .bind(c.id)
                .bind(c.checkpoint)
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
            return Ok(());
        }
        if matches!(f, Failure::Busy) {
            // Nothing was dispatched. Retain the effect identity and retry after
            // a bounded delay without exhausting paid-call attempts.
            sqlx::query("UPDATE memory_jobs SET state='queued',reason='concurrency',attempts=greatest(0,attempts-1),lease=NULL,lease_until=NULL,available_at=clock_timestamp()+interval '5 seconds' WHERE id=$1 AND lease=$2 AND state='running'")
                .bind(c.id).bind(c.token).execute(&self.pool).await?;
            return Ok(());
        }
        let reason = match f {
            Failure::Transient => "transient",
            Failure::Timeout => "timeout",
            Failure::Permanent => "permanent",
            Failure::Unavailable => "unavailable",
            Failure::InvalidOutput => "invalid_output",
            Failure::Refused => "refused",
            Failure::Uncertain => "outcome_unknown",
            Failure::Cancelled | Failure::Busy => unreachable!(),
            Failure::Quota => "quota",
            Failure::ProviderOutage => "provider_outage",
            Failure::Credentials => "credentials",
            Failure::JudgeIsWriter => "judge_is_writer",
        };
        sqlx::query("UPDATE memory_jobs SET state=CASE WHEN attempts>=max_attempts OR $3 IN ('permanent','unavailable','invalid_output','refused','outcome_unknown','quota','credentials','judge_is_writer') THEN 'failed' ELSE 'queued' END,reason=CASE WHEN attempts>=max_attempts AND $3 IN ('transient','timeout') THEN 'retry_exhausted' ELSE $3 END,lease=NULL,lease_until=NULL,available_at=clock_timestamp()+make_interval(secs=>least(300,power(2,least(attempts,8)))::double precision) WHERE id=$1 AND lease=$2 AND state='running'")
            .bind(c.id).bind(c.token).bind(reason).execute(&self.pool).await?;
        Ok(())
    }
}
