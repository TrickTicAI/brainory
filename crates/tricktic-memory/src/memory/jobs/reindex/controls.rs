//! Explicit cancellation/resume and non-content progress receipts.
use super::*;
impl Reindex {
    pub(super) async fn run_status(&self, a: &mut Access, id: Uuid) -> Result<Value> {
        let row=sqlx::query("SELECT * FROM memory_embedding_reindexes WHERE id=$1 AND binding_id=$2 AND actor_id=$3")
            .bind(id).bind(a.scope.binding_id).bind(a.scope.actor_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        let space = Self::stored_space(a, row.try_get("space_id")?).await?;
        let captured: Option<Reference> = row
            .try_get::<Option<Value>, _>("reference")?
            .map(serde_json::from_value)
            .transpose()?;
        let current = captured.is_some_and(|r| r.scope == a.scope && r.fence == a.fence);
        let selection: Option<Selection> = if current {
            row.try_get::<Option<Value>, _>("selection")?
                .map(serde_json::from_value)
                .transpose()?
        } else {
            None
        };
        let counts:(i64,i64,i64,i64)=sqlx::query_as("SELECT count(*),count(*) FILTER(WHERE state='indexed'),count(*) FILTER(WHERE state='skipped'),count(*) FILTER(WHERE state IN ('pending','queued')) FROM memory_embedding_work WHERE reindex_id=$1")
            .bind(id).fetch_one(&mut *a.tx).await?;
        let child:Option<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',j.id,'revision',j.revision,'state',j.state,'reason',j.reason,'checkpoint',j.checkpoint,'dispatched',j.dispatched) FROM memory_embedding_work w JOIN memory_jobs j ON j.id=w.job_id WHERE w.reindex_id=$1 AND w.state='queued' ORDER BY w.ordinal LIMIT 1")
            .bind(id).fetch_optional(&mut *a.tx).await?;
        let mut missing = 0;
        let mut digest = None;
        if let Some(selection) = &selection {
            let sources = source::manifest(a, selection).await?;
            for (s, _) in &sources {
                if !source::oversized(s) && !source::indexed(a, s, &space.encoding).await? {
                    missing += 1;
                }
            }
            digest = Some(
                self.switch_digest(
                    a,
                    id,
                    &space,
                    &sources.iter().map(|(s, _)| s.clone()).collect::<Vec<_>>(),
                )
                .await?,
            );
        }
        let pointer = Self::pointer(a).await?;
        let state: String = row.try_get("state")?;
        let state = if current {
            state.as_str()
        } else {
            "needs_refresh"
        };
        let next = if !current {
            "Current source or policy changed. Review a fresh scope/cost preview."
        } else if child.as_ref().is_some_and(|j| j["state"] == "failed") {
            "Review the provider usage receipt before resuming or confirming new paid work."
        } else if state == "paused" {
            "Review current progress and resume this confirmed scope when ready."
        } else if state == "running" && row.try_get::<bool, _>("continuous")? {
            "Indexing this current item in the selected read space. A saved receipt is not indexed readiness."
        } else if state == "running" {
            "Backfill is running. The read-space selection is unchanged."
        } else if missing > 0 {
            "Review a fresh preview for corrected or newly eligible sources before switching."
        } else {
            "Review shadow comparison, then explicitly switch the read space."
        };
        Ok(
            json!({"id":id,"revision":row.try_get::<i64,_>("revision")?,"state":state,
            "reason":row.try_get::<Option<String>,_>("reason")?,"space":space,"selection":selection,
            "progress":{"total":counts.0,"indexed":counts.1,"skipped":counts.2,"remaining":counts.3},"job":child,
            "current_missing_vectors":missing,"switch_digest":digest,"read_space":pointer.0,"previous_space":pointer.1,"read_revision":pointer.2,
            "next_action":next}),
        )
    }
    pub(super) async fn control(
        &self,
        a: &mut Access,
        id: Uuid,
        revision: i64,
        resume: bool,
    ) -> Result<Value> {
        let row=sqlx::query("SELECT state,revision,reference FROM memory_embedding_reindexes WHERE id=$1 AND binding_id=$2 AND actor_id=$3 FOR UPDATE")
            .bind(id).bind(a.scope.binding_id).bind(a.scope.actor_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        if row.try_get::<i64, _>("revision")? != revision {
            return Err(Error::Conflict);
        }
        if !matches!(
            row.try_get::<String, _>("state")?.as_str(),
            "running" | "paused"
        ) {
            return Err(Error::Conflict);
        }
        if !resume {
            sqlx::query("UPDATE memory_embedding_reindexes SET state='paused',reason='cancelled',revision=revision+1 WHERE id=$1").bind(id).execute(&mut *a.tx).await?;
            sqlx::query("UPDATE memory_jobs j SET state='failed',reason='unavailable',lease=NULL,lease_until=NULL FROM memory_embedding_work w WHERE w.reindex_id=$1 AND w.job_id=j.id AND w.state='queued' AND j.state IN ('queued','running')")
                .bind(id).execute(&mut *a.tx).await?;
        } else {
            let reference: Reference = serde_json::from_value(
                row.try_get::<Option<Value>, _>("reference")?
                    .ok_or(Error::Conflict)?,
            )?;
            if reference.scope != a.scope || reference.fence != a.fence {
                return Err(Error::Conflict);
            }
            let jobs:Vec<(Uuid,String)>=sqlx::query_as("SELECT j.id,j.state FROM memory_embedding_work w JOIN memory_jobs j ON j.id=w.job_id WHERE w.reindex_id=$1 AND w.state='queued' FOR UPDATE OF j")
                .bind(id).fetch_all(&mut *a.tx).await?;
            for (job, state) in jobs {
                if matches!(state.as_str(), "queued" | "running") {
                    continue;
                }
                let uncertain:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_job_effects e JOIN memory_provider_usage u ON u.id=e.effect_id WHERE e.job_id=$1 AND (u.state<>'succeeded' OR u.response IS NULL OR u.created_at<=clock_timestamp()-interval '15 minutes'))")
                    .bind(job).fetch_one(&mut *a.tx).await?;
                if uncertain {
                    return Err(Error::Unknown);
                }
                let changed=sqlx::query("UPDATE memory_jobs SET state='queued',reason=NULL,attempts=0,lease=NULL,lease_until=NULL,available_at=clock_timestamp() WHERE id=$1 AND payload IS NOT NULL AND reference IS NOT NULL")
                    .bind(job).execute(&mut *a.tx).await?;
                if changed.rows_affected() != 1 {
                    return Err(Error::Conflict);
                }
            }
            sqlx::query("UPDATE memory_embedding_reindexes SET state='running',reason=NULL,revision=revision+1 WHERE id=$1").bind(id).execute(&mut *a.tx).await?;
            queue::schedule(&mut a.tx, &reference, id, None).await?;
        }
        sqlx::query("UPDATE memory_embedding_pending SET state=$2,reason=CASE WHEN $2='paused' THEN 'cancelled' ELSE NULL END,available_at=clock_timestamp() WHERE reindex_id=$1")
            .bind(id).bind(if resume { "queued" } else { "paused" }).execute(&mut *a.tx).await?;
        self.run_status(a, id).await
    }
    /// Bounded orchestrator hook: resumes scheduling after a tombstone cancelled
    /// a batch. It never retries an uncertain provider effect or changes policy.
    pub async fn pump(&self, scope: &Scope, fence: &Fence, id: Uuid) -> Result<Value> {
        let mut a = self.access(scope, fence, true).await?;
        let row=sqlx::query("SELECT state,reference FROM memory_embedding_reindexes WHERE id=$1 AND binding_id=$2 AND actor_id=$3 FOR UPDATE")
            .bind(id).bind(scope.binding_id).bind(scope.actor_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        if row.try_get::<String, _>("state")? == "running" {
            let reference: Reference = serde_json::from_value(
                row.try_get::<Option<Value>, _>("reference")?
                    .ok_or(Error::Conflict)?,
            )?;
            if reference.scope != a.scope || reference.fence != a.fence {
                return Err(Error::Conflict);
            }
            queue::schedule(&mut a.tx, &reference, id, None).await?;
        }
        let result = self.run_status(&mut a, id).await?;
        a.commit().await?;
        Ok(result)
    }
}
