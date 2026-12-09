use super::*;
use crate::memory::ports::{self, Permit};
use registry::Failure;
use std::{
    future::Future,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

pub struct Context {
    worker: Worker,
    claim: Claim,
    called: AtomicBool,
}
impl Context {
    pub async fn repository(
        &self,
        p: &dyn ports::Repository,
        identity: &crate::memory::reference::Identity,
        commits: &crate::memory::reference::Commits,
        excluded: &[String],
    ) -> std::result::Result<Value, Failure> {
        let r = self.reference();
        if r.sources.len() != 1 || r.sources[0].family != "references" {
            return Err(Failure::Refused);
        }
        let mut a = self
            .worker
            .gate(&self.claim.submission)
            .await
            .map_err(Error::failure)?;
        self.worker
            .lease(&mut a, &self.claim)
            .await
            .map_err(Error::failure)?;
        let source = crate::memory::reference::admit(&mut a.tx, r, &r.sources[0])
            .await
            .map_err(|e| Error::from(e).failure())?;
        if source
            .try_get::<Value, _>("identity")
            .map_err(|_| Failure::Refused)?
            != serde_json::json!(identity)
            || source
                .try_get::<Option<Value>, _>("observed")
                .map_err(|_| Failure::Refused)?
                != Some(serde_json::json!(commits))
            || source
                .try_get::<Vec<String>, _>("excluded_paths")
                .map_err(|_| Failure::Refused)?
                != excluded
            || !source
                .try_get::<bool, _>("observed_available")
                .map_err(|_| Failure::Refused)?
        {
            return Err(Failure::Refused);
        }
        a.commit().await.map_err(|e| Error::from(e).failure())?;
        self.dispatch(None, Duration::from_secs(5), |permit| async move {
            p.page(&permit, identity, commits, excluded, self.checkpoint())
                .await
        })
        .await
    }
    pub fn checkpoint(&self) -> i64 {
        self.claim.checkpoint
    }
    pub fn job_id(&self) -> Uuid {
        self.claim.id
    }
    pub fn reference(&self) -> &Reference {
        &self.claim.submission.reference
    }
    /// One bounded external effect per checkpoint. Adapters must implement
    /// idempotency/receipt lookup for effect_id, including uncertain outcomes.
    async fn dispatch<'a, F, Fut>(
        &'a self,
        cloud: Option<bool>,
        timeout: Duration,
        f: F,
    ) -> std::result::Result<Value, Failure>
    where
        F: FnOnce(Permit<'a>) -> Fut,
        Fut: Future<Output = std::result::Result<Value, Failure>>,
    {
        if self.called.swap(true, Ordering::SeqCst) {
            return Err(Failure::Permanent);
        }
        let c = &self.claim;
        // Persist intent before bytes leave. A lost acknowledgement remains
        // visibly dispatched and will reuse the same effect identity.
        let mut a = self
            .worker
            .gate(&c.submission)
            .await
            .map_err(Error::failure)?;
        self.worker.lease(&mut a, c).await.map_err(Error::failure)?;
        let effect:Uuid=sqlx::query_scalar("INSERT INTO memory_job_effects(job_id,checkpoint,effect_id,state) VALUES($1,$2,$3,'dispatching') ON CONFLICT(job_id,checkpoint) DO UPDATE SET job_id=excluded.job_id RETURNING effect_id")
            .bind(c.id).bind(c.checkpoint).bind(Uuid::new_v4()).fetch_one(&mut *a.tx).await.map_err(|_|Failure::Transient)?;
        sqlx::query("UPDATE memory_jobs SET dispatched=true WHERE id=$1")
            .bind(c.id)
            .execute(&mut *a.tx)
            .await
            .map_err(|_| Failure::Transient)?;
        a.commit().await.map_err(|e| Error::from(e).failure())?;
        // Re-admit after durable intent. Serialize the bounded call with policy
        // updates; revocation wins before admission or after this in-flight call.
        // No network operation can start after an acknowledged policy fence.
        let mut a = self
            .worker
            .gate(&c.submission)
            .await
            .map_err(Error::failure)?;
        if let Some(cloud) = cloud {
            let allowed:bool=sqlx::query_scalar("SELECT model_allowed AND (NOT $2 OR cloud_allowed) AND revision=$3 FROM memory_job_egress WHERE binding_id=$1 FOR SHARE")
                .bind(c.submission.reference.scope.binding_id).bind(cloud).bind(c.submission.reference.egress_revision).fetch_optional(&mut *a.tx).await.map_err(|_|Failure::Transient)?.unwrap_or(false);
            if !allowed {
                return Err(Failure::Unavailable);
            }
        }
        self.worker.lease(&mut a, c).await.map_err(Error::failure)?;
        let permit = Permit {
            reference: &c.submission.reference,
            effect_id: effect,
            internal: true,
        };
        let value = if timeout > Duration::from_secs(5) {
            // Long model calls release source/policy/job locks so pause, revoke,
            // erase and cancellation can take effect during the response.
            a.commit().await.map_err(|e| Error::from(e).failure())?;
            let cancellation = async {
                // EX-228: a storage error is not a cancellation. One failed
                // check used to end the call, and its retry then found the
                // unacknowledged call and failed for good (outcome unknown).
                // Policy, lease or grant refusals still end it at once.
                let mut failing_since: Option<std::time::Instant> = None;
                loop {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    let check = async {
                        let mut live = self.worker.gate(&c.submission).await?;
                        self.worker.lease(&mut live, c).await?;
                        live.commit().await.map_err(Error::from)
                    };
                    match check.await {
                        Ok(()) => failing_since = None,
                        Err(Error::Transient) => {
                            let since = *failing_since.get_or_insert_with(std::time::Instant::now);
                            if since.elapsed() >= STORAGE_GRACE {
                                return Err(Failure::Transient);
                            }
                        }
                        Err(e) => return Err(e.failure()),
                    }
                }
                #[allow(unreachable_code)]
                Err::<Value, Failure>(Failure::Permanent)
            };
            let value = tokio::select! {
                value=tokio::time::timeout(timeout,f(permit))=>value.map_err(|_|Failure::Timeout)??,
                failure=cancellation=>return failure,
            };
            a = self
                .worker
                .gate(&c.submission)
                .await
                .map_err(Error::failure)?;
            self.worker.lease(&mut a, c).await.map_err(Error::failure)?;
            value
        } else {
            tokio::time::timeout(timeout, f(permit))
                .await
                .map_err(|_| Failure::Timeout)??
        };
        if serde_json::to_vec(&value)
            .map_err(|_| Failure::Permanent)?
            .len()
            > 65536
        {
            return Err(Failure::Permanent);
        }
        sqlx::query("UPDATE memory_job_effects SET state='acknowledged' WHERE effect_id=$1")
            .bind(effect)
            .execute(&mut *a.tx)
            .await
            .map_err(|_| Failure::Transient)?;
        a.commit().await.map_err(|e| Error::from(e).failure())?;
        Ok(value)
    }
    pub async fn model(
        &self,
        p: &dyn ports::Model,
        surface: &str,
        input: &Value,
    ) -> std::result::Result<Value, Failure> {
        if serde_json::to_vec(input)
            .map_err(|_| Failure::Permanent)?
            .len()
            > crate::memory::providers::generation::input_limit(input).max(65536)
        {
            return Err(Failure::Permanent);
        }
        let timeout = p.timeout();
        if timeout.is_zero() || timeout > Duration::from_secs(181) {
            return Err(Failure::Permanent);
        }
        self.dispatch(Some(p.cloud()), timeout, |permit| async move {
            p.call(&permit, surface, input).await
        })
        .await
    }
    pub async fn history(
        &self,
        p: &dyn ports::History,
        task: Uuid,
        run: Option<Uuid>,
        limit: u16,
    ) -> std::result::Result<Value, Failure> {
        if !(1..=200).contains(&limit) {
            return Err(Failure::Permanent);
        }
        self.dispatch(None, Duration::from_secs(5), |permit| async move {
            p.owned_history(&permit, task, run, limit).await
        })
        .await
    }
    pub async fn artifact(
        &self,
        p: &dyn ports::Artifacts,
        id: Uuid,
        max_bytes: u32,
    ) -> std::result::Result<Value, Failure> {
        if !(1..=16384).contains(&max_bytes) {
            return Err(Failure::Permanent);
        }
        self.dispatch(None, Duration::from_secs(5), |permit| async move {
            let bytes = p.read(&permit, id, max_bytes).await?;
            if bytes.len() > max_bytes as usize {
                return Err(Failure::Permanent);
            }
            Ok(serde_json::json!(bytes))
        })
        .await
    }
    pub async fn host(
        &self,
        p: &dyn ports::Host,
        id: Uuid,
        action: ports::HostAction,
    ) -> std::result::Result<Value, Failure> {
        if self.reference().purpose == Purpose::Replay {
            return Err(Failure::Permanent);
        }
        self.dispatch(None, Duration::from_secs(5), |permit| async move {
            p.command(&permit, id, action).await
        })
        .await
    }
}
impl Worker {
    pub async fn run_one(&self) -> Result<bool> {
        let Some(c) = self.claim().await? else {
            return Ok(false);
        };
        self.execute(c).await?;
        Ok(true)
    }
    pub async fn execute(&self, c: Claim) -> Result<()> {
        let handler = self.registry.get(&c.submission.kind)?.1.clone();
        let ctx = Context {
            worker: self.clone(),
            claim: c,
            called: AtomicBool::new(false),
        };
        let c = &ctx.claim;
        let window = if crate::memory::providers::generation::worker_kind(&c.submission.kind) {
            crate::memory::providers::generation::WORKER_WINDOW
        } else {
            Duration::from_secs(20)
        };
        // Protect source reads even if a claim was held/restored before execute.
        match self.gate(&c.submission).await {
            Ok(mut a) => {
                self.lease(&mut a, c).await?;
                a.commit().await?;
            }
            Err(e) => {
                let policy = matches!(e, Error::Denied | Error::NotFound | Error::Conflict);
                self.fail(c, e.failure()).await?;
                return if policy { Err(e) } else { Ok(()) };
            }
        }
        // Renew a short lease while this execute future is alive. Dropping the
        // runner/process also drops the heartbeat; the next worker can reclaim
        // within 30 seconds plus bounded retry backoff, even for generation jobs.
        let heartbeat = async {
            loop {
                tokio::time::sleep(Duration::from_secs(10)).await;
                // EX-228: one failed renewal is not a lost lease. The next
                // renewal, 10 s later, still finds the 30 s lease; a lease
                // that has run out fails renewal with Error::Lease.
                match self.renew(c).await {
                    Ok(()) | Err(Error::Transient) => {}
                    Err(e) => return Err(e),
                }
            }
            #[allow(unreachable_code)]
            Ok::<(), Error>(())
        };
        let result = tokio::select! {
            result = tokio::time::timeout(window, handler.execute(&ctx, &c.submission.payload)) => result,
            result = heartbeat => {
                self.fail(c, result.err().unwrap_or(Error::Lease).failure()).await?;
                return Ok(());
            }
        };
        let step = match result {
            Ok(Ok(s)) => s,
            Ok(Err(f)) => {
                self.fail(c, f).await?;
                return Ok(());
            }
            Err(_) => {
                self.fail(c, Failure::Timeout).await?;
                return Ok(());
            }
        };
        // EX-202: a Writer step carries its conversation part and up to ten facts.
        if c.checkpoint >= 4096 || serde_json::to_vec(&step.result)?.len() > 512 * 1024 {
            self.fail(c, Failure::Permanent).await?;
            return Ok(());
        }
        // EX-228: saving a step waits on locks other jobs of the same
        // project hold. A lock wait here used to leave the job running until
        // its lease ran out, which used up one of its attempts. Retry the leaf
        // commit a few times within this claim, renewing the lease, then
        // record the failure at once with its real reason.
        let mut delay = Duration::from_millis(500);
        let mut tries = 0;
        let failure = loop {
            tries += 1;
            let mut a = match self.commit_admission(&c.submission).await {
                Ok(a) => a,
                Err(e) => {
                    let policy = matches!(e, Error::Denied | Error::NotFound | Error::Conflict);
                    self.fail(c, e.failure()).await?;
                    return if policy { Err(e) } else { Ok(()) };
                }
            };
            self.lease(&mut a, c).await?;
            // Leaf commit must be DB-only, bounded and share this transaction.
            let failure = match tokio::time::timeout(
                Duration::from_secs(5),
                handler.commit(&mut a.tx, &c.submission.reference, &step.result),
            )
            .await
            {
                Ok(Ok(())) => {
                    let committed=sqlx::query("UPDATE memory_jobs SET state=$2,checkpoint=checkpoint+1,attempts=0,lease=NULL,lease_until=NULL,payload=CASE WHEN $3 THEN NULL ELSE payload END,available_at=clock_timestamp() WHERE id=$1 AND lease=$4 AND state='running' AND lease_until>clock_timestamp()")
                        .bind(c.id).bind(if step.done {"succeeded"} else {"queued"}).bind(step.done).bind(c.token).execute(&mut *a.tx).await;
                    match committed {
                        Ok(done) if done.rows_affected() == 1 => match a.commit().await {
                            Ok(()) => return Ok(()),
                            // The transaction is gone; nothing to roll back.
                            Err(e) => match Error::from(e) {
                                Error::Transient if tries < COMMIT_TRIES => {
                                    tokio::time::sleep(delay).await;
                                    delay *= 2;
                                    self.renew(c).await?;
                                    continue;
                                }
                                Error::Transient => break Failure::Transient,
                                e => return Err(e),
                            },
                        },
                        Ok(_) => return Err(Error::Lease),
                        Err(_) => Failure::Transient,
                    }
                }
                Ok(Err(Error::Transient)) => Failure::Transient,
                Ok(Err(e)) => return Err(e),
                // Cancelled leaf writes must roll back and release their locks
                // before failure recording acquires the job row. Do not strand
                // the claim until lease expiry or fail the worker's queue drain.
                Err(_) => Failure::Timeout,
            };
            a.tx.rollback().await?;
            // A leaf that outlived its deadline is not retried here: it keeps
            // the existing timeout accounting. Lock waits and other storage
            // errors are retried within this claim.
            if tries >= COMMIT_TRIES || matches!(failure, Failure::Timeout) {
                break failure;
            }
            tokio::time::sleep(delay).await;
            delay *= 2;
            self.renew(c).await?;
        };
        self.fail(c, failure).await?;
        Ok(())
    }
    async fn commit_admission(&self, submission: &Submission) -> Result<Access> {
        // Retain the already computed step/effect identity while a reader is
        // delivering. Each failed transaction is dropped before the delay. A
        // policy refusal exits immediately; sustained infrastructure failure
        // returns to the existing durable retry/backoff path with payload intact.
        tokio::time::timeout(Duration::from_secs(2), async {
            let mut delay = Duration::from_millis(10);
            loop {
                #[cfg(test)]
                let started = std::time::Instant::now();
                match self.commit_gate(submission).await {
                    Err(Error::Transient) => {
                        // Back off while readers are active instead of repeatedly
                        // rebuilding admission at a fixed 100 Hz per worker.
                        tokio::time::sleep(delay).await;
                        delay = (delay * 2).min(Duration::from_millis(80));
                        #[cfg(test)]
                        if let Ok(path) = std::env::var("TRICKTIC_HOSTING_CHILD_ADMISSION") {
                            use std::io::Write;
                            // Report completed application retry waits as well
                            // as PostgreSQL waits; survive the fixture's crash.
                            std::fs::OpenOptions::new()
                                .create(true)
                                .append(true)
                                .open(path)
                                .expect("fixture admission journal")
                                .write_all(
                                    format!("{}\n", started.elapsed().as_micros()).as_bytes(),
                                )
                                .expect("fixture admission wait");
                        }
                    }
                    result => return result,
                }
            }
        })
        .await
        .unwrap_or(Err(Error::Transient))
    }

    async fn renew(&self, c: &Claim) -> Result<()> {
        let mut a = self.gate(&c.submission).await?;
        self.lease(&mut a, c).await?;
        let renewed = sqlx::query("UPDATE memory_jobs SET lease_until=clock_timestamp()+make_interval(secs=>$3) WHERE id=$1 AND lease=$2 AND state='running' AND lease_until>clock_timestamp()")
            .bind(c.id).bind(c.token).bind(self.lease.as_secs_f64()).execute(&mut *a.tx).await?;
        if renewed.rows_affected() != 1 {
            return Err(Error::Lease);
        }
        a.commit().await?;
        Ok(())
    }
    /// Bounded outbox delivery. Duplicate receipts are expected after a crash;
    /// consumers deduplicate event_id. Content is never in these events.
    pub async fn flush_events(&self, sink: &dyn ports::Events) -> Result<usize> {
        if !self.enabled {
            return Err(Error::Unavailable);
        }
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "DELETE FROM memory_job_events WHERE created_at<clock_timestamp()-interval '30 days'",
        )
        .execute(&mut *tx)
        .await?;
        let rows=sqlx::query("SELECT * FROM memory_job_events WHERE delivered_at IS NULL ORDER BY created_at,event_id LIMIT 32 FOR UPDATE SKIP LOCKED").fetch_all(&mut *tx).await?;
        let mut count = 0;
        for r in rows {
            let id: Uuid = r.try_get("event_id")?;
            let event = serde_json::json!({"job_id":r.try_get::<Uuid,_>("job_id")?,"revision":r.try_get::<i64,_>("revision")?,"state":r.try_get::<String,_>("state")?,"reason":r.try_get::<Option<String>,_>("reason")?,"checkpoint":r.try_get::<i64,_>("checkpoint")?});
            let published =
                tokio::time::timeout(Duration::from_secs(1), sink.publish(id, &event)).await;
            if !matches!(published, Ok(Ok(()))) {
                // Release the row locks before returning: a dropped transaction
                // rolls back later, and the next flush would skip these events.
                tx.rollback().await?;
                return Err(Error::Unavailable);
            }
            sqlx::query(
                "UPDATE memory_job_events SET delivered_at=clock_timestamp() WHERE event_id=$1",
            )
            .bind(id)
            .execute(&mut *tx)
            .await?;
            count += 1;
        }
        tx.commit().await?;
        Ok(count)
    }
}
