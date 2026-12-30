//! Continuous indexing uses the same preview, admission, durable effects and
//! publication fences as manual repair. No model selection or read switch here.
use super::*;

const PAGE: i64 = 16;
/// Continuous index jobs queued or running at once, across bindings. EX-200:
/// one at a time, the 30-second scheduler tick indexed at most about 120
/// memories an hour; after the re-save of 26 November 2026 1,616 memories
/// still had no vector 10 to 14 hours later, so recall found them by words
/// only (4 of 22 saved-but-not-returned benchmark cases). Each tick now admits
/// up to this many; the worker's job and provider ceilings still apply.
pub(super) const CONTINUOUS_JOBS: i64 = 8;
/// Due rows read per tick: last tick's admissions come back for their
/// readiness check first, so a page of 16 left about 4 places a tick for new
/// admissions (27 November 2026 copy: 893 memories in 240 ticks, not 1,683).
const DUE: i64 = PAGE + 2 * CONTINUOUS_JOBS;
/// Per unchanged source and embedding space. Count retired runs, not the
/// rebuildable pending cache (which also counts unrelated capacity errors).
const RETRY_DELAYS_MINUTES: [i32; 6] = [1, 2, 4, 8, 16, 30];

/// Job reasons are only a first filter. A lease expiry, for example, can
/// leave a dispatched provider receipt underneath a retryable job reason.
fn retryable(reason: Option<&str>) -> bool {
    matches!(
        reason,
        Some(
            "unavailable"
                | "timeout"
                | "retry_exhausted"
                | "transient"
                | "provider_outage"
                | "quota"
        )
    )
}

impl Reindex {
    /// A lost trigger/import is repaired a page at a time. Item rows are the
    /// durable source of truth; each tracked row is re-admitted every ten minutes.
    pub async fn advance_continuous(&self) -> Result<usize> {
        if !self.enabled {
            return Err(Error::Unavailable);
        }
        let fixture = self.providers.context().fixture();
        sqlx::query("INSERT INTO memory_embedding_pending(binding_id,item_id,item_revision) SELECT v.binding_id,v.id,v.revision FROM memory_item_versions v JOIN memory_item_store_state s ON s.binding_id=v.binding_id WHERE s.fixture_only=$1 AND v.is_latest AND v.status='active' AND v.payload IS NOT NULL AND NOT EXISTS(SELECT 1 FROM memory_embedding_pending q WHERE q.binding_id=v.binding_id AND q.item_id=v.id) AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=v.tenant_id AND (f.lineage_id=v.lineage_id OR EXISTS(SELECT 1 FROM memory_item_sources src WHERE src.tenant_id=v.tenant_id AND src.item_id=v.id AND src.incarnation_id=f.source_incarnation))) ORDER BY v.created_at,v.id LIMIT $2 ON CONFLICT DO NOTHING")
            .bind(fixture).bind(PAGE).execute(&self.pool).await?;
        // EX-270: memories still without a vector come before the periodic
        // recheck of indexed ones. With 12,341 indexed memories each due every
        // ten minutes and 32 rows a tick, a new memory waited about three
        // hours behind rechecks before its first embedding attempt.
        // Keep one place for the oldest recheck even under sustained intake.
        let due: Vec<(Uuid, String)> = sqlx::query_as(
            "WITH due AS (
                SELECT q.binding_id,q.item_id,q.available_at,q.state='indexed' AS indexed,
                       row_number() OVER (PARTITION BY q.state='indexed' ORDER BY q.available_at,q.binding_id,q.item_id) AS position
                FROM memory_embedding_pending q JOIN memory_item_store_state s ON s.binding_id=q.binding_id
                WHERE s.fixture_only=$1 AND q.available_at<=clock_timestamp()
             ) SELECT binding_id,item_id FROM due
               ORDER BY position>1,indexed,available_at,binding_id,item_id LIMIT $2",
        )
            .bind(fixture).bind(DUE).fetch_all(&self.pool).await?;
        for (binding, item) in &due {
            // Never expose provider bodies, item content or raw database errors.
            if let Err(error) = self.continuous_item(*binding, item, fixture).await {
                let reason = match error {
                    Error::Quota | Error::Busy => "capacity",
                    Error::Contention(reason) => reason,
                    Error::Denied => "policy",
                    Error::Conflict => "changed",
                    Error::NotFound => "source_unavailable",
                    _ => "unavailable",
                };
                if reason == "unavailable" {
                    tracing::warn!(target: "memory_embedding_continuous", %error, "continuous index item deferred");
                }
                // EX-270: one item's failure never ends the tick. A tick that
                // stopped at its first failing row left every later due row
                // unchecked, so new memories waited hours without a vector.
                if let Err(error) = sqlx::query("UPDATE memory_embedding_pending SET state=CASE WHEN state IN ('queued','failed','paused') THEN state WHEN $3 IN ('policy','source_unavailable') THEN 'excluded' ELSE 'pending' END,reason=$3,last_failure_reason=$3,last_failure_at=CASE WHEN state='failed' THEN last_failure_at ELSE clock_timestamp() END,failure_count=failure_count+1,checked_at=clock_timestamp(),available_at=clock_timestamp()+CASE WHEN $3 IN ('capacity','changed','database_deadlock','database_lock_timeout','database_serialization') THEN interval '1 second' ELSE interval '60 seconds' END WHERE binding_id=$1 AND item_id=$2")
                    .bind(binding).bind(item).bind(reason).execute(&self.pool).await
                {
                    tracing::warn!(target: "memory_embedding_continuous", error = %Error::from(error), "continuous index deferral not recorded");
                }
            }
        }
        Ok(due.len())
    }

    async fn continuous_item(&self, binding: Uuid, item: &str, fixture: bool) -> Result<()> {
        let Some((scope, fence)) = account::owner_principal(&self.pool, binding, fixture).await?
        else {
            return Err(Error::Denied);
        };
        let mut a = self.access(&scope, &fence, true).await?;
        let row = sqlx::query("SELECT identity_mac,reindex_id FROM memory_embedding_pending WHERE binding_id=$1 AND item_id=$2 AND available_at<=clock_timestamp() FOR UPDATE SKIP LOCKED")
            .bind(binding).bind(item).fetch_optional(&mut *a.tx).await?;
        let Some(row) = row else {
            return Ok(());
        };
        // Respect learning controls even though the underlying manual repair
        // capability deliberately supports owner management in read-only mode.
        if a.learning().is_err() {
            return Self::continuous_state(a, item, "paused", Some("learning_paused")).await;
        }
        let Some(read) = Self::pointer(&mut a).await?.0 else {
            return Self::continuous_state(a, item, "excluded", Some("no_read_space")).await;
        };
        let space = self.space(&mut a, read).await?;
        let value: Option<Value> = sqlx::query_scalar("SELECT payload FROM memory_item_versions WHERE binding_id=$1 AND id=$2 AND is_latest AND status='active'")
            .bind(binding).bind(item).fetch_optional(&mut *a.tx).await?.flatten();
        let Some(value) = value else {
            sqlx::query("DELETE FROM memory_embedding_pending WHERE binding_id=$1 AND item_id=$2")
                .bind(binding)
                .bind(item)
                .execute(&mut *a.tx)
                .await?;
            return Ok(a.commit().await?);
        };
        let record: Record = serde_json::from_value(value)?;
        let mut selection = Selection {
            item_ids: vec![item.into()],
            ..Default::default()
        };
        if let domain::Applicability::Workspace { observation } = &record.applicability {
            selection.workspace_id = Some(observation.workspace_id);
            selection.observation_id = Some(observation.id);
        }
        // A single item's manifest can exceed the source limit. Waiting
        // for a free job slot cannot fix that. Recheck on the exclusion cadence.
        let sources = match source::manifest(&mut a, &selection).await {
            Err(Error::Quota) => {
                return Self::continuous_state(a, item, "excluded", Some("source_limit")).await
            }
            result => result?,
        };
        let Some((source, _)) = sources.first() else {
            return Self::continuous_state(a, item, "excluded", Some("source_or_applicability"))
                .await;
        };
        if source::oversized(source) {
            return Self::continuous_state(a, item, "excluded", Some("oversized")).await;
        }
        if source::indexed(&mut a, source, &space.encoding).await? {
            return Self::continuous_state(a, item, "indexed", None).await;
        }
        let identity = mac(
            a.secret,
            &json!({"source":source,"scope":a.scope,"fence":a.fence,"space":space}),
        )?;
        let tracked =
            if row.try_get::<Option<String>, _>("identity_mac")?.as_deref() == Some(&identity) {
                row.try_get::<Option<Uuid>, _>("reindex_id")?
            } else {
                None
            };
        // Recover linkage from durable effects if the derived cache was lost.
        // In particular a restore/cache rebuild cannot retry an unknown call.
        let previous: Option<Uuid> = if tracked.is_some() {
            tracked
        } else {
            sqlx::query_scalar("SELECT r.id FROM memory_embedding_reindexes r JOIN memory_embedding_work w ON w.reindex_id=r.id WHERE r.continuous AND r.binding_id=$1 AND r.space_id=$2 AND w.item_id=$3 AND w.source=$4 AND r.reference->'scope'=$5 AND r.reference->'fence'=$6 AND r.state NOT IN ('ready','failed') ORDER BY r.created_at DESC,r.id LIMIT 1")
                .bind(binding).bind(read).bind(item).bind(json!(source)).bind(json!(a.scope)).bind(json!(a.fence)).fetch_optional(&mut *a.tx).await?
        };
        if let Some(run) = previous {
            let state: Option<(String, Option<String>)> = sqlx::query_as("SELECT CASE WHEN r.state='paused' THEN 'paused' WHEN j.state IN ('failed','cancelled') THEN 'failed' ELSE 'queued' END,coalesce(j.reason,r.reason) FROM memory_embedding_reindexes r LEFT JOIN memory_embedding_work w ON w.reindex_id=r.id LEFT JOIN memory_jobs j ON j.id=w.job_id WHERE r.id=$1 AND r.state NOT IN ('ready','failed') LIMIT 1")
                .bind(run).fetch_optional(&mut *a.tx).await?;
            if let Some((state, mut reason)) = state {
                sqlx::query("UPDATE memory_embedding_pending SET identity_mac=$3,reindex_id=$4 WHERE binding_id=$1 AND item_id=$2")
                    .bind(binding).bind(item).bind(&identity).bind(run).execute(&mut *a.tx).await?;
                // The worker also records a refused embedding as outcome_unknown.
                // Override that label only with positive receipts for *every*
                // effect. Wait for actual recovery before spending the six
                // retries on an outage that can last days.
                if state == "failed" && reason.as_deref() == Some("outcome_unknown") {
                    let (refused, recovered): (bool, bool) = sqlx::query_as(
                        "SELECT count(*)>0 AND bool_and((u.binding_id=$2 AND u.surface='memory.embedding'
                                AND u.state='failed' AND u.failure->>'class'='quota') IS TRUE),
                            coalesce(bool_and(EXISTS (
                                SELECT 1 FROM memory_provider_usage ok
                                WHERE ok.tenant_id=u.tenant_id AND ok.surface=u.surface
                                  AND ok.assignment=u.assignment AND ok.state='succeeded'
                                  AND ok.created_at>u.created_at
                            )),false)
                         FROM memory_embedding_work w
                         JOIN memory_job_effects e ON e.job_id=w.job_id
                         LEFT JOIN memory_provider_usage u ON u.id=e.effect_id
                         WHERE w.reindex_id=$1",
                    )
                    .bind(run)
                    .bind(binding)
                    .fetch_one(&mut *a.tx)
                    .await?;
                    if refused {
                        if !recovered {
                            return Self::continuous_state(a, item, "failed", Some("quota")).await;
                        }
                        reason = Some("quota".into());
                    }
                }
                if state != "failed" || !retryable(reason.as_deref()) {
                    return Self::continuous_state(a, item, &state, reason.as_deref()).await;
                }
                // An in-flight, successful or uncertain effect cannot be replaced
                // just because the worker lost its lease or the job timed out.
                let (safe, retired): (bool, i64) = sqlx::query_as(
                    "SELECT NOT EXISTS (
                        SELECT 1 FROM memory_embedding_work w
                        JOIN memory_job_effects e ON e.job_id=w.job_id
                        LEFT JOIN memory_provider_usage u ON u.id=e.effect_id
                        WHERE w.reindex_id=$1 AND (u.state='failed' AND
                            u.failure->>'class' IN ('unavailable','quota','timeout')) IS NOT TRUE
                     ), (SELECT count(*) FROM memory_embedding_reindexes r
                         JOIN memory_embedding_work w ON w.reindex_id=r.id
                         WHERE r.continuous AND r.binding_id=$2 AND r.space_id=$3
                           AND w.item_id=$4 AND w.source=$5 AND r.state='failed' AND r.reason='retried')",
                )
                .bind(run).bind(binding).bind(read).bind(item).bind(json!(source))
                .fetch_one(&mut *a.tx).await?;
                if !safe {
                    return Self::continuous_state(a, item, "failed", Some("outcome_unknown"))
                        .await;
                }
                let Some(delay) = RETRY_DELAYS_MINUTES.get(retired as usize) else {
                    return Self::continuous_state(a, item, "failed", Some("retry_limit")).await;
                };
                // Both the wake-up and the eligibility check use the same
                // deadline. An early recheck cannot move that deadline.
                let due: bool = sqlx::query_scalar(
                    "UPDATE memory_embedding_pending SET state='failed',reason=$3,last_failure_reason=$3,
                        failure_count=failure_count+CASE WHEN state='failed' THEN 0 ELSE 1 END,
                        last_failure_at=CASE WHEN state='failed' THEN coalesce(last_failure_at,now()) ELSE now() END,
                        checked_at=now(),available_at=(CASE WHEN state='failed' THEN coalesce(last_failure_at,now()) ELSE now() END)
                            +make_interval(mins=>$4)
                     WHERE binding_id=$1 AND item_id=$2 RETURNING available_at<=now()",
                )
                .bind(binding).bind(item).bind(&reason).bind(delay)
                .fetch_one(&mut *a.tx).await?;
                if !due {
                    return Ok(a.commit().await?);
                }
                let updated = sqlx::query("UPDATE memory_embedding_reindexes SET state='failed',reason='retried',revision=revision+1 WHERE id=$1 AND state='running'")
                    .bind(run).execute(&mut *a.tx).await?;
                if updated.rows_affected() != 1 {
                    return Err(Error::Conflict);
                }
            }
        }
        // Globally admit at most `CONTINUOUS_JOBS` continuous jobs at a time and
        // leave both job and provider ceilings to the existing worker. Save
        // backlog wins.
        sqlx::query("SELECT singleton FROM memory_job_limits WHERE singleton FOR UPDATE")
            .fetch_one(&mut *a.tx)
            .await?;
        let busy: bool = sqlx::query_scalar("SELECT (SELECT count(*) FROM memory_embedding_reindexes r JOIN memory_embedding_work w ON w.reindex_id=r.id JOIN memory_jobs j ON j.id=w.job_id WHERE r.continuous AND j.state IN ('queued','running'))>=$1 OR EXISTS(SELECT 1 FROM memory_jobs WHERE kind IN ('memory.agent_write_judge','memory.candidate_judge') AND state IN ('queued','running') AND payload IS NOT NULL) OR EXISTS(SELECT 1 FROM memory_learning_queue q WHERE q.kind='memory.agent_write_judge' AND q.state='pending' AND q.available_at<=clock_timestamp() AND q.expires_at>clock_timestamp() AND EXISTS(SELECT 1 FROM memory_job_egress e WHERE e.binding_id=q.binding_id AND e.model_allowed) AND (NOT q.payload @> '{\"automatic_decision\":true}' OR EXISTS(SELECT 1 FROM memory_write_candidates c WHERE c.binding_id=q.binding_id AND c.id=q.subject AND c.payload IS NOT NULL AND c.status IN ('pending','deferred'))))")
            .bind(CONTINUOUS_JOBS).fetch_one(&mut *a.tx).await?;
        if busy {
            return Err(Error::Busy);
        }
        let preview: Preview = serde_json::from_value(
            self.preview(
                &mut a,
                PreviewRequest {
                    assignment_revision: space.assignment_revision,
                    space_id: Some(read),
                    selection,
                },
            )
            .await?,
        )?;
        if !preview.activation_allowed {
            return Self::continuous_state(a, item, "excluded", Some("provider_policy")).await;
        }
        let run = self
            .activate(
                &mut a,
                Confirm {
                    preview_id: preview.id,
                    preview_revision: preview.revision,
                    digest: preview.digest,
                },
            )
            .await?;
        let run: Uuid = serde_json::from_value(run["id"].clone())?;
        sqlx::query("UPDATE memory_embedding_reindexes SET continuous=true WHERE id=$1")
            .bind(run)
            .execute(&mut *a.tx)
            .await?;
        sqlx::query("UPDATE memory_embedding_pending SET state='queued',reason=NULL,identity_mac=$3,reindex_id=$4,checked_at=clock_timestamp(),available_at=clock_timestamp()+interval '30 seconds' WHERE binding_id=$1 AND item_id=$2")
            .bind(binding).bind(item).bind(identity).bind(run).execute(&mut *a.tx).await?;
        Ok(a.commit().await?)
    }

    async fn continuous_state(
        mut a: Access,
        item: &str,
        state: &str,
        reason: Option<&str>,
    ) -> Result<()> {
        sqlx::query("UPDATE memory_embedding_pending SET state=$3,reason=$4,last_failure_reason=CASE WHEN $3='failed' THEN coalesce($4,'unavailable') ELSE last_failure_reason END,last_failure_at=CASE WHEN $3='failed' AND (state<>'failed' OR last_failure_at IS NULL) THEN clock_timestamp() ELSE last_failure_at END,failure_count=failure_count+CASE WHEN $3='failed' AND state<>'failed' THEN 1 ELSE 0 END,checked_at=clock_timestamp(),available_at=clock_timestamp()+CASE WHEN $3='queued' THEN interval '30 seconds' ELSE interval '10 minutes' END WHERE binding_id=$1 AND item_id=$2")
            .bind(a.scope.binding_id).bind(item).bind(state).bind(reason).execute(&mut *a.tx).await?;
        Ok(a.commit().await?)
    }

    pub(super) async fn continuous_health(a: &mut Access) -> Result<Value> {
        let rows: Vec<Value> = sqlx::query_scalar("SELECT jsonb_build_object('state',q.state,'reason',q.reason,'count',count(*),'over_one_day',count(*) FILTER(WHERE q.state IN ('pending','queued','failed') AND q.first_pending_at<now()-interval '1 day'),'oldest_age_seconds',extract(epoch FROM clock_timestamp()-min(q.first_pending_at))::bigint,'last_checked_at',max(q.checked_at),'last_failure_reason',q.last_failure_reason,'last_failure_at',max(q.last_failure_at),'failure_count',sum(q.failure_count)) FROM memory_embedding_pending q JOIN memory_item_versions v ON v.binding_id=q.binding_id AND v.id=q.item_id WHERE q.binding_id=$1 AND v.sensitivity=ANY($2) GROUP BY q.state,q.reason,q.last_failure_reason ORDER BY q.state,q.reason")
            .bind(a.scope.binding_id).bind(&a.scope.sensitivities).fetch_all(&mut *a.tx).await?;
        let extraction: Value = sqlx::query_scalar("SELECT jsonb_build_object('runs',count(*),'facts',coalesce(sum(fact_count),0),'empty_extractions',count(*) FILTER(WHERE fact_count=0),'dropped_facts',coalesce(sum(dropped),0)) FROM memory_consolidation_runs WHERE binding_id=$1 AND sensitivity=ANY($2) AND snapshot IS NOT NULL AND created_at>clock_timestamp()-interval '24 hours'")
            .bind(a.scope.binding_id).bind(&a.scope.sensitivities).fetch_one(&mut *a.tx).await?;
        let saves: Vec<Value> = sqlx::query_scalar("SELECT jsonb_build_object('state',status,'count',count(*),'correction_targets',count(*) FILTER(WHERE payload#>'{proposal,target}' IS NOT NULL AND payload#>'{proposal,target}'<>'null'::jsonb)) FROM memory_write_candidates WHERE binding_id=$1 AND sensitivity=ANY($2) AND payload IS NOT NULL AND created_at>clock_timestamp()-interval '24 hours' GROUP BY status ORDER BY status")
            .bind(a.scope.binding_id).bind(&a.scope.sensitivities).fetch_all(&mut *a.tx).await?;
        let dispositions: Vec<Value> = sqlx::query_scalar("SELECT jsonb_build_object('operation',d.operation,'reason',d.reason,'count',count(*)) FROM memory_consolidation_decisions d JOIN memory_consolidation_runs r ON r.job_id=d.job_id WHERE d.binding_id=$1 AND r.sensitivity=ANY($2) AND d.payload IS NOT NULL AND d.created_at>clock_timestamp()-interval '24 hours' GROUP BY d.operation,d.reason ORDER BY d.operation,d.reason")
            .bind(a.scope.binding_id).bind(&a.scope.sensitivities).fetch_all(&mut *a.tx).await?;
        Ok(
            json!({"write_lifecycle":{"window_hours":24,"extraction":extraction,"saves":saves,"duplicate_correction_dispositions":dispositions,"labeled_acceptance_accuracy":null,"useful_omission_accuracy":null,"limitations":"Outcome counts are not labeled correctness. Unmeasured quality stays unavailable."},"states":rows,"readiness":"A saved receipt is not indexed readiness; only a current eligible vector is ready.","reconciliation_seconds":600,"batch_items":PAGE,"due_items":DUE,"continuous_job_limit":CONTINUOUS_JOBS,"regression_thresholds":{"pending_age_seconds":900,"failed_items":0},"coverage":"Use a current eligibility preview; cached lifecycle counts are not coverage."}),
        )
    }
}
