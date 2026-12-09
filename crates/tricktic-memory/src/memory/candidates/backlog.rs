//! EX-14 R-5: the one-time judge pass over proposals that waited for the
//! owner before this release (Metrix imports, front-door suggestions saved
//! before EX-08 and judge work EX-08 left for the owner). The owner's
//! operator script calls it per binding: a dry run counts, a run queues one
//! paced batch for the judge under the existing hourly cap. Queueing is
//! idempotent, so an interrupted pass resumes where it stopped.
use super::*;
use crate::memory::jobs::processing::consolidation::judge;

impl ItemStore {
    pub async fn judge_backlog(
        &self,
        scope: &Scope,
        fence: &Fence,
        dry_run: bool,
        limit: i64,
    ) -> Result<Value> {
        if scope.actor_kind != ActorKind::Owner {
            return Err(Error::Denied);
        }
        if !(1..=50).contains(&limit) {
            return Err(Error::Invalid);
        }
        let mut a = self
            .access(scope, fence, "memory.manage_content", !dry_run)
            .await?;
        a.learning()?;
        // Work queued for a binding without the judge applied would only
        // expire, so a run there is refused; a dry run reports it.
        let judge_applied:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_job_egress e JOIN memory_provider_assignments m USING(binding_id) WHERE e.binding_id=$1 AND e.model_allowed AND m.surface='memory.distill_quality_judge' AND m.active->>'state'='model')")
            .bind(scope.binding_id).fetch_one(&mut *a.tx).await?;
        if !dry_run && !judge_applied {
            return Err(Error::Conflict);
        }
        // Waiting: undecided, and not already queued or being judged.
        let ids:Vec<String>=sqlx::query_scalar("SELECT c.id FROM memory_write_candidates c WHERE c.binding_id=$1 AND c.payload IS NOT NULL AND c.status IN ('pending','deferred') AND c.sensitivity=ANY($2) AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=c.tenant_id AND (f.lineage_id=ANY(c.lineages) OR f.source_incarnation=ANY(c.source_incarnations))) AND NOT EXISTS(SELECT 1 FROM memory_learning_queue q LEFT JOIN memory_jobs j ON j.id=q.job_id WHERE q.binding_id=c.binding_id AND q.kind=$3 AND q.subject=c.id AND ((q.state='pending' AND q.expires_at>clock_timestamp() AND q.payload @> '{\"automatic_decision\":true}') OR (q.state='submitted' AND j.state IN ('queued','running')))) ORDER BY c.created_at,c.id LIMIT 5000")
            .bind(scope.binding_id).bind(&scope.sensitivities).bind(AGENT_WRITE_JUDGE).fetch_all(&mut *a.tx).await?;
        let mut reasons = serde_json::Map::new();
        let (mut to_judge, mut to_reject, mut queued, mut rejected) = (0, 0, 0, 0);
        for id in &ids {
            let c = match a.candidate(id).await {
                Ok(c) => c,
                Err(Error::NotFound | Error::Denied) => continue,
                Err(e) => return Err(e),
            };
            let reason = settle::unjudgeable(&c).or_else(|| {
                (c.proposal.record.scope_type != scope.scope_type
                    || c.proposal.record.scope_id != scope.upstream_project_id)
                    .then_some("scope_not_this_binding")
            });
            if let Some(reason) = reason {
                to_reject += 1;
                let n = reasons.get(reason).and_then(Value::as_i64).unwrap_or(0);
                reasons.insert(reason.into(), json!(n + 1));
            } else {
                to_judge += 1;
            }
            if dry_run || queued + rejected >= limit {
                continue;
            }
            if let Some(reason) = reason {
                a.finish_candidate(&c, "rejected", None, settle::rejection(reason))
                    .await?;
                rejected += 1;
            } else {
                // Replaces a stale EX-08 row (refused, finished or never
                // run) with a fresh one under the owner's current Fence.
                sqlx::query("DELETE FROM memory_learning_queue WHERE binding_id=$1 AND kind=$2 AND subject=$3")
                    .bind(scope.binding_id).bind(AGENT_WRITE_JUDGE).bind(&c.id).execute(&mut *a.tx).await?;
                judge::queue(&mut a.tx, scope, fence, &c, 0)
                    .await
                    .map_err(|_| Error::Unavailable)?;
                queued += 1;
            }
        }
        if rejected > 0 {
            a.advance().await?;
        }
        a.commit().await?;
        Ok(json!({
            "dry_run":dry_run,"judge_applied":judge_applied,"waiting":ids.len(),
            "to_judge":to_judge,"to_reject":to_reject,"reject_reasons":reasons,
            "queued":queued,"rejected":rejected,
            "remaining":ids.len() as i64-queued-rejected,
        }))
    }
}

impl ItemStore {
    /// Scheduled EX-14 routing only: never rejects or approves an owner-only
    /// proposal. Existing owner flags remain as strict-judge input and history.
    pub(in crate::memory) async fn route_review_backlog(
        &self,
        scope: &Scope,
        fence: &Fence,
    ) -> Result<Value> {
        if scope.actor_kind != ActorKind::Owner {
            return Ok(
                json!({"queued":0,"reason":"The schedule has no owner grant for legacy review routing."}),
            );
        }
        let mut a = self
            .access(scope, fence, "memory.manage_content", true)
            .await?;
        a.learning()?;
        let applied:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_job_egress e JOIN memory_provider_assignments m USING(binding_id) WHERE e.binding_id=$1 AND e.model_allowed AND m.surface='memory.distill_quality_judge' AND m.active->>'state'='model')")
            .bind(scope.binding_id).fetch_one(&mut *a.tx).await?;
        if !applied {
            a.commit().await?;
            return Ok(
                json!({"queued":0,"reason":"The existing candidate judge is not enabled; owner proposals are retained."}),
            );
        }
        let ids:Vec<String>=sqlx::query_scalar("SELECT c.id FROM memory_write_candidates c WHERE c.binding_id=$1 AND c.payload IS NOT NULL AND c.status IN ('pending','deferred') AND (c.owner_action_required OR c.payload->>'owner_required'='true') AND c.sensitivity=ANY($2) AND NOT EXISTS(SELECT 1 FROM memory_learning_queue q LEFT JOIN memory_jobs j ON j.id=q.job_id WHERE q.binding_id=c.binding_id AND q.kind=$3 AND q.subject=c.id AND (q.payload @> '{\"automatic_decision\":true}' OR (q.state='submitted' AND j.state IN ('queued','running')))) ORDER BY c.created_at,c.id LIMIT 5000")
            .bind(scope.binding_id).bind(&scope.sensitivities).bind(AGENT_WRITE_JUDGE).fetch_all(&mut *a.tx).await?;
        let mut queued = 0;
        let mut retained = serde_json::Map::new();
        for id in ids {
            let c = match a.candidate(&id).await {
                Ok(c) => c,
                Err(Error::Denied | Error::NotFound) => continue,
                Err(e) => return Err(e),
            };
            let reason = settle::unjudgeable(&c).or_else(|| {
                (c.proposal.record.scope_type != scope.scope_type
                    || c.proposal.record.scope_id != scope.upstream_project_id)
                    .then_some("scope_not_this_binding")
            });
            if let Some(reason) = reason {
                let count = retained.get(reason).and_then(Value::as_u64).unwrap_or(0);
                retained.insert(reason.into(), json!(count + 1));
            } else if queued < 50 {
                // A terminal pre-EX-14 queue row is not an owner decision.
                // Retain its job/reviews; replace only the obsolete dispatch row.
                sqlx::query("DELETE FROM memory_learning_queue WHERE binding_id=$1 AND kind=$2 AND subject=$3 AND NOT payload @> '{\"automatic_decision\":true}'")
                    .bind(scope.binding_id).bind(AGENT_WRITE_JUDGE).bind(&c.id).execute(&mut *a.tx).await?;
                queued += usize::from(
                    judge::queue(&mut a.tx, scope, fence, &c, 0)
                        .await
                        .map_err(|_| Error::Unavailable)?,
                );
            }
        }
        a.commit().await?;
        Ok(
            json!({"queued":queued,"retained_for_owner":retained,"reason":"Eligible legacy proposals use the EX-14 judge; owner-only decisions remain unchanged."}),
        )
    }
}
