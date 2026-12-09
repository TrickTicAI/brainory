//! EX-31: advances the account-wide re-index a Search model change starts.
//! Each project backfills a separate index in bounded chunks and switches its
//! reads only when every memory is indexed; until then it reads its old index.
//! Nothing is truncated or deleted, and a cancelled run leaves reads alone.
//!
//! The owner started the run for the whole account. Each project's work runs
//! under that project's own stored owner grant, resolved here with the same
//! checks a request makes; no capability is added and a project without a
//! live owner grant is reported as blocked.
use super::*;
use memory_protocol::memory::{retrieval::ModelSpace, ActorKind, Mode};

/// Memories per backfill; progress is reported at each chunk boundary.
const CHUNK: usize = 200;
/// Projects advanced per schedule tick.
const BATCH: i64 = 8;
/// Backfills that may fail on a provider call before the project is failed.
const ATTEMPTS: i32 = 3;

struct Outcome {
    state: &'static str,
    reason: Option<String>,
    reindex: Option<Uuid>,
    progress: Option<(i64, i64)>,
    failed_attempt: bool,
}
impl Outcome {
    fn new(state: &'static str, reason: Option<&str>) -> Self {
        Self {
            state,
            reason: reason.map(str::to_owned),
            reindex: None,
            progress: None,
            failed_attempt: false,
        }
    }
}

/// The project's live owner grant as the Scope and Fence its requests carry.
pub(in crate::memory) async fn owner_principal(
    pool: &PgPool,
    binding: Uuid,
    fixture: bool,
) -> Result<Option<(Scope, Fence)>> {
    let row = sqlx::query("SELECT a.id AS tenant_id,g.actor_id,v.installation_id,v.id AS authority_id,v.epoch,b.id AS binding_id,b.revision AS binding_revision,b.repository_id,b.scope_type,a.upstream_owner_id,b.upstream_project_id,g.revision AS grant_revision,g.capabilities,g.sensitivities,g.read_only,s.policy_epochs,s.permission_revision,s.deletion_watermark,s.mode,s.paused FROM memory_facade_grants g JOIN memory_facade_bindings b ON b.id=g.binding_id JOIN memory_facade_accounts a ON a.id=b.account_id JOIN memory_facade_authorities v ON v.id=a.authority_id JOIN memory_item_store_state s ON s.binding_id=b.id WHERE b.id=$1 AND g.actor_kind='owner' AND 'memory.manage_models'=ANY(g.capabilities) AND NOT g.read_only AND g.revoked_at IS NULL AND g.expires_at>clock_timestamp() AND security_authority_current(g.security_generation) AND b.revoked_at IS NULL AND a.revoked_at IS NULL AND v.revoked_at IS NULL AND s.fixture_only=$2 AND s.restore_ready ORDER BY g.expires_at DESC,g.id LIMIT 1")
        .bind(binding).bind(fixture).fetch_optional(pool).await?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some((
        Scope {
            tenant_id: row.try_get("tenant_id")?,
            actor_id: row.try_get("actor_id")?,
            installation_id: row.try_get("installation_id")?,
            authority_id: row.try_get("authority_id")?,
            authority_epoch: row.try_get("epoch")?,
            binding_id: row.try_get("binding_id")?,
            binding_revision: row.try_get("binding_revision")?,
            repository_id: row.try_get("repository_id")?,
            scope_type: row.try_get("scope_type")?,
            upstream_owner_id: row.try_get("upstream_owner_id")?,
            upstream_project_id: row.try_get("upstream_project_id")?,
            actor_kind: ActorKind::Owner,
            grant_revision: row.try_get("grant_revision")?,
            capabilities: row.try_get("capabilities")?,
            sensitivities: row.try_get("sensitivities")?,
            read_only: row.try_get("read_only")?,
        },
        Fence {
            policy_epochs: row.try_get("policy_epochs")?,
            permission_revision: row.try_get("permission_revision")?,
            deletion_watermark: row.try_get("deletion_watermark")?,
            paused: row.try_get("paused")?,
            mode: match row.try_get::<String, _>("mode")?.as_str() {
                "learn" => Mode::Learn,
                "off" => Mode::Off,
                _ => Mode::ReadOnly,
            },
        },
    )))
}

impl Reindex {
    /// Worker schedule: one bounded batch of projects across running runs,
    /// least recently visited first. Returns how many projects it visited.
    pub async fn advance_accounts(&self) -> Result<usize> {
        if !self.enabled {
            return Err(Error::Unavailable);
        }
        let fixture = self.providers.context().fixture();
        let due: Vec<(Uuid, i64, Uuid, i32)> = sqlx::query_as("SELECT p.run_id,r.default_revision,p.binding_id,p.attempts FROM memory_account_reindex_projects p JOIN memory_account_reindexes r ON r.id=p.run_id JOIN memory_facade_bindings b ON b.id=p.binding_id JOIN memory_item_store_state s ON s.binding_id=b.id WHERE r.state='running' AND s.fixture_only=$2 AND p.state IN ('waiting','indexing','blocked') ORDER BY p.updated_at,p.binding_id LIMIT $1")
            .bind(BATCH).bind(fixture).fetch_all(&self.pool).await?;
        for (run, default_revision, binding, attempts) in &due {
            let mut outcome = match self
                .advance_project(*run, *default_revision, *binding, fixture)
                .await
            {
                Ok(outcome) => outcome,
                // Locks, a changed fence or a closed policy: reported and
                // tried again on a later tick.
                Err(e) => Outcome::new("blocked", Some(&e.to_string())),
            };
            let attempts = attempts + i32::from(outcome.failed_attempt);
            if outcome.failed_attempt && attempts >= ATTEMPTS {
                outcome = Outcome::new(
                    "failed",
                    Some("Provider calls kept failing. Check the account and its usage, then start again."),
                );
            }
            sqlx::query("UPDATE memory_account_reindex_projects SET state=$3,reason=$4,reindex_id=coalesce($5,reindex_id),attempts=$6,total=coalesce($7,total),indexed=coalesce($8,indexed),updated_at=clock_timestamp() WHERE run_id=$1 AND binding_id=$2 AND EXISTS(SELECT 1 FROM memory_account_reindexes WHERE id=$1 AND state='running')")
                .bind(run).bind(binding).bind(outcome.state).bind(outcome.reason).bind(outcome.reindex).bind(attempts).bind(outcome.progress.map(|p| p.0)).bind(outcome.progress.map(|p| p.1)).execute(&self.pool).await?;
        }
        sqlx::query("UPDATE memory_account_reindexes r SET state=CASE WHEN EXISTS(SELECT 1 FROM memory_account_reindex_projects p WHERE p.run_id=r.id AND p.state='failed') THEN 'failed' ELSE 'ready' END,finished_at=clock_timestamp(),revision=r.revision+1 WHERE r.state='running' AND NOT EXISTS(SELECT 1 FROM memory_account_reindex_projects p WHERE p.run_id=r.id AND p.state NOT IN ('ready','failed'))")
            .execute(&self.pool).await?;
        Ok(due.len())
    }

    async fn advance_project(
        &self,
        run: Uuid,
        default_revision: i64,
        binding: Uuid,
        fixture: bool,
    ) -> Result<Outcome> {
        let live: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_facade_bindings WHERE id=$1 AND revoked_at IS NULL)")
            .bind(binding).fetch_one(&self.pool).await?;
        if !live {
            return Ok(Outcome::new("ready", Some("The project was removed.")));
        }
        let assignment: Option<(Option<i64>, Option<String>)> = sqlx::query_as("SELECT default_revision,active->>'state' FROM memory_provider_assignments WHERE binding_id=$1 AND surface='memory.embedding'")
            .bind(binding).fetch_optional(&self.pool).await?;
        let Some((Some(followed), state)) = assignment else {
            return Ok(Outcome::new("waiting", Some("Picking up the new setting.")));
        };
        if followed != default_revision {
            return Ok(Outcome::new("waiting", Some("Picking up the new setting.")));
        }
        if state.as_deref() != Some("model") {
            return Ok(Outcome::new(
                "ready",
                Some("This project has its Search model off."),
            ));
        }
        let Some((scope, fence)) = owner_principal(&self.pool, binding, fixture).await? else {
            return Ok(Outcome::new(
                "blocked",
                Some("The project has no current owner access for model settings."),
            ));
        };
        let mut a = self.access(&scope, &fence, true).await?;
        // A cancel takes this row first; work never starts after it.
        let running: Option<String> = sqlx::query_scalar(
            "SELECT state FROM memory_account_reindexes WHERE id=$1 AND state='running' FOR SHARE",
        )
        .bind(run)
        .fetch_optional(&mut *a.tx)
        .await?;
        if running.is_none() {
            return Ok(Outcome::new("waiting", None));
        }
        let (revision, model) = self.providers.embedding_selection(&mut a, None).await?;
        let target = embeddings::space::validate(&model, revision)?;
        let pointer = Self::pointer(&mut a).await?;
        if let Some(read) = pointer.0 {
            if Self::stored_space(&mut a, read).await?.encoding == target {
                return Ok(Outcome::new("ready", None));
            }
        }
        let backfill: Option<(Uuid, i64)> = sqlx::query_as("SELECT r.id,r.revision FROM memory_embedding_reindexes r JOIN memory_embedding_spaces e ON e.id=r.space_id WHERE r.binding_id=$1 AND r.actor_id=$2 AND r.state='running' AND e.assignment_revision=$3 ORDER BY r.created_at DESC,r.id LIMIT 1")
            .bind(binding).bind(scope.actor_id).bind(revision).fetch_optional(&mut *a.tx).await?;
        if let Some((id, backfill_revision)) = backfill {
            let stuck: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_embedding_work w JOIN memory_jobs j ON j.id=w.job_id WHERE w.reindex_id=$1 AND w.state='queued' AND j.state IN ('failed','cancelled'))")
                .bind(id).fetch_one(&mut *a.tx).await?;
            if !stuck {
                let mut outcome = Outcome::new("indexing", None);
                outcome.reindex = Some(id);
                return Ok(outcome);
            }
            // An uncertain provider call is never repeated. The backfill is
            // paused and a later tick starts a fresh one for what is missing.
            self.control(&mut a, id, backfill_revision, false).await?;
            a.commit().await?;
            let mut outcome = Outcome::new(
                "indexing",
                Some("A provider call failed; trying the remaining memories again."),
            );
            outcome.failed_attempt = true;
            return Ok(outcome);
        }
        let sources = match source::manifest(&mut a, &Selection::default()).await {
            Err(Error::Quota) => return Ok(Outcome::new(
                "failed",
                Some(
                    "This project holds more than 10,000 memories, more than one re-index covers.",
                ),
            )),
            sources => sources?,
        };
        let mut total = 0;
        let mut missing = Vec::new();
        for (s, _) in &sources {
            // Oversized memories are never embedded; they stay keyword-only.
            if source::oversized(s) {
                continue;
            }
            total += 1;
            if !source::indexed(&mut a, s, &target).await? {
                missing.push(s.id.clone());
            }
        }
        let indexed = total - missing.len() as i64;
        if missing.is_empty() {
            self.switch_complete(&mut a, revision, &model, &target, pointer)
                .await?;
            a.commit().await?;
            let mut outcome = Outcome::new("ready", None);
            outcome.progress = Some((total, total));
            return Ok(outcome);
        }
        missing.truncate(CHUNK);
        let request = PreviewRequest {
            assignment_revision: revision,
            space_id: None,
            selection: Selection {
                workspace_id: None,
                observation_id: None,
                item_ids: missing,
            },
        };
        let preview: Preview = serde_json::from_value(self.preview(&mut a, request).await?)?;
        if !preview.activation_allowed {
            let mut outcome = Outcome::new(
                "blocked",
                Some("Background model access is off for this project, or its model rules or account key do not allow the Search model."),
            );
            outcome.progress = Some((total, indexed));
            return Ok(outcome);
        }
        let started = self
            .activate(
                &mut a,
                Confirm {
                    preview_id: preview.id,
                    preview_revision: preview.revision,
                    digest: preview.digest,
                },
            )
            .await?;
        a.commit().await?;
        let mut outcome = Outcome::new("indexing", None);
        outcome.reindex = started["id"].as_str().and_then(|id| id.parse().ok());
        outcome.progress = Some((total, indexed));
        Ok(outcome)
    }

    /// Points the project's reads at its complete new index. The owner chose
    /// the model for the whole account from the calibrated list, so this
    /// switch does not wait for a per-project rank comparison; the previous
    /// index stays recorded for rollback and is not removed.
    async fn switch_complete(
        &self,
        a: &mut Access,
        revision: i64,
        model: &Model,
        target: &ModelSpace,
        pointer: (Option<Uuid>, Option<Uuid>, i64),
    ) -> Result<()> {
        self.providers
            .embedding_admission(a, model, &a.scope.sensitivities.clone())
            .await?;
        let space: Uuid = sqlx::query_scalar("INSERT INTO memory_embedding_spaces(id,binding_id,assignment_revision,assignment,model_space,state) VALUES($1,$2,$3,$4,$5,'ready') ON CONFLICT(binding_id,assignment_revision) DO UPDATE SET state='ready' WHERE memory_embedding_spaces.state<>'retired' RETURNING id")
            .bind(Uuid::new_v4()).bind(a.scope.binding_id).bind(revision).bind(serde_json::to_value(model)?).bind(serde_json::to_value(target)?).fetch_optional(&mut *a.tx).await?.ok_or(Error::Conflict)?;
        if self.space(a, space).await?.encoding != *target {
            return Err(Error::Conflict);
        }
        sqlx::query("INSERT INTO memory_embedding_reads(binding_id,space_id,previous_space_id,revision) VALUES($1,$2,$3,$4) ON CONFLICT(binding_id) DO UPDATE SET space_id=excluded.space_id,previous_space_id=excluded.previous_space_id,revision=excluded.revision")
            .bind(a.scope.binding_id).bind(space).bind(pointer.0).bind(pointer.2 + 1).execute(&mut *a.tx).await?;
        sqlx::query("INSERT INTO memory_retrieval_config(binding_id,model_space,provider_allowed,cloud_allowed) VALUES($1,$2,true,$3) ON CONFLICT(binding_id) DO UPDATE SET model_space=excluded.model_space,provider_allowed=true,cloud_allowed=excluded.cloud_allowed")
            .bind(a.scope.binding_id).bind(serde_json::to_value(target)?).bind(model.placement == memory_protocol::memory::providers::Placement::Cloud).execute(&mut *a.tx).await?;
        Ok(())
    }
}
