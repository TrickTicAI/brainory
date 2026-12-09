//! The account-wide re-index a Search model change starts. This module owns
//! the run and its per-project rows; the worker advances them
//! (`jobs::reindex::account`). Each project backfills a separate index and
//! reads from its old one until the new one is complete. Nothing is deleted.
use super::*;

impl Providers {
    pub(super) async fn index_view(&self, a: &mut Access) -> Result<api::Index> {
        type Run = (
            Uuid,
            i64,
            String,
            Value,
            time::OffsetDateTime,
            Option<time::OffsetDateTime>,
        );
        let run: Option<Run> = sqlx::query_as("SELECT id,revision,state,model,started_at,finished_at FROM memory_account_reindexes WHERE account_id=$1 ORDER BY started_at DESC,id DESC LIMIT 1")
            .bind(a.scope.tenant_id).fetch_optional(&mut *a.tx).await?;
        let Some((id, revision, state, model, started, finished)) = run else {
            return Ok(api::Index {
                state: api::IndexState::Idle,
                revision: 0,
                model: None,
                started_at: None,
                finished_at: None,
                projects: api::IndexProjects::default(),
                memories: api::IndexMemories::default(),
                problems: vec![],
                message: "No account-wide re-index has run. Changing the Search model starts one."
                    .into(),
            });
        };
        let counts: Vec<(String, i64, i64, i64)> = sqlx::query_as("SELECT state,count(*),coalesce(sum(total),0)::bigint,coalesce(sum(indexed),0)::bigint FROM memory_account_reindex_projects WHERE run_id=$1 GROUP BY state")
            .bind(id).fetch_all(&mut *a.tx).await?;
        let mut projects = api::IndexProjects::default();
        let mut memories = api::IndexMemories::default();
        for (project_state, count, total, indexed) in counts {
            projects.total += count;
            memories.total += total;
            memories.indexed += indexed;
            match project_state.as_str() {
                "ready" => projects.ready += count,
                "indexing" => projects.indexing += count,
                "blocked" => projects.blocked += count,
                "failed" => projects.failed += count,
                _ => projects.waiting += count,
            }
        }
        let problems: Vec<(String, String, String, Option<String>)> = sqlx::query_as("SELECT b.scope_type,b.upstream_project_id,p.state,p.reason FROM memory_account_reindex_projects p JOIN memory_facade_bindings b ON b.id=p.binding_id WHERE p.run_id=$1 AND p.state IN ('blocked','failed') ORDER BY p.state,b.upstream_project_id LIMIT 50")
            .bind(id).fetch_all(&mut *a.tx).await?;
        let state = match state.as_str() {
            "running" => api::IndexState::Running,
            "ready" => api::IndexState::Ready,
            "failed" => api::IndexState::Failed,
            _ => api::IndexState::Cancelled,
        };
        Ok(api::Index {
            state,
            revision,
            model: serde_json::from_value::<Model>(model)
                .ok()
                .map(|m| self.model_ref(&m)),
            started_at: Some(formatted(started)),
            finished_at: finished.map(formatted),
            projects,
            memories,
            problems: problems
                .into_iter()
                .map(|(scope, project, state, reason)| api::IndexProblem {
                    project: if scope == "global_user" {
                        "Global memory".into()
                    } else {
                        project
                    },
                    state,
                    reason,
                })
                .collect(),
            message: match state {
                api::IndexState::Running => "Re-indexing. Search keeps using each project's old index until its new one is complete.",
                api::IndexState::Ready => "Every project searches with the new index.",
                api::IndexState::Failed => "Some projects could not be re-indexed and keep their old index. Start again to retry them.",
                api::IndexState::Cancelled => "Cancelled. Projects that had not switched keep their old index; nothing was removed. Start again to continue.",
                api::IndexState::Idle => "",
            }
            .into(),
        })
    }

    /// Stops the running run, if any, and pauses its backfills. Vectors
    /// already written stay; reads are not touched.
    async fn stop_index(&self, a: &mut Access, expected: Option<i64>) -> Result<bool> {
        let run: Option<(Uuid, i64)> = sqlx::query_as("SELECT id,revision FROM memory_account_reindexes WHERE account_id=$1 AND state='running' FOR UPDATE")
            .bind(a.scope.tenant_id).fetch_optional(&mut *a.tx).await?;
        let Some((id, revision)) = run else {
            return Ok(false);
        };
        if expected.is_some_and(|e| e != revision) {
            return Err(Error::Conflict);
        }
        sqlx::query("UPDATE memory_account_reindexes SET state='cancelled',finished_at=clock_timestamp(),revision=revision+1 WHERE id=$1")
            .bind(id).execute(&mut *a.tx).await?;
        let paused: Vec<Uuid> = sqlx::query_scalar("UPDATE memory_embedding_reindexes r SET state='paused',reason='cancelled',revision=r.revision+1 FROM memory_account_reindex_projects p WHERE p.run_id=$1 AND p.reindex_id=r.id AND r.state='running' RETURNING r.id")
            .bind(id).fetch_all(&mut *a.tx).await?;
        sqlx::query("UPDATE memory_jobs j SET state='failed',reason='unavailable',lease=NULL,lease_until=NULL FROM memory_embedding_work w WHERE w.reindex_id=ANY($1) AND w.job_id=j.id AND w.state='queued' AND j.state IN ('queued','running')")
            .bind(&paused).execute(&mut *a.tx).await?;
        Ok(true)
    }

    pub(super) async fn cancel_index(&self, a: &mut Access, expected: i64) -> Result<()> {
        if !self.stop_index(a, Some(expected)).await? {
            return Err(Error::Conflict);
        }
        record(a, "index", "search", "cancelled", json!({})).await
    }

    /// Starts a run for the account's current Search model and returns
    /// whether one started (none when Search is off). `expected` is the
    /// newest run's revision when the owner asks directly; a model change
    /// passes `None` and replaces any running run.
    pub(super) async fn start_index(&self, a: &mut Access, expected: Option<i64>) -> Result<bool> {
        if let Some(expected) = expected {
            let newest: Option<i64> = sqlx::query_scalar("SELECT revision FROM memory_account_reindexes WHERE account_id=$1 ORDER BY started_at DESC,id DESC LIMIT 1 FOR UPDATE")
                .bind(a.scope.tenant_id).fetch_optional(&mut *a.tx).await?;
            if newest.unwrap_or(0) != expected {
                return Err(Error::Conflict);
            }
        }
        self.stop_index(a, None).await?;
        let default: Option<(i64, Value)> = sqlx::query_as("SELECT revision,assignment FROM memory_account_model_defaults WHERE account_id=$1 AND surface='memory.embedding'")
            .bind(a.scope.tenant_id).fetch_optional(&mut *a.tx).await?;
        let model = match default {
            Some((revision, assignment)) => match serde_json::from_value::<Assignment>(assignment)?
            {
                Assignment::Model { selection } => Some((revision, *selection)),
                _ => None,
            },
            None => None,
        };
        let Some((revision, model)) = model else {
            // An explicit start needs a Search model to index for.
            return if expected.is_some() {
                Err(Error::Conflict)
            } else {
                Ok(false)
            };
        };
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_account_reindexes(id,account_id,default_revision,model,actor_id) VALUES($1,$2,$3,$4,$5)")
            .bind(id).bind(a.scope.tenant_id).bind(revision).bind(serde_json::to_value(&model)?).bind(a.scope.actor_id).execute(&mut *a.tx).await?;
        let projects = sqlx::query("INSERT INTO memory_account_reindex_projects(run_id,binding_id) SELECT $1,b.id FROM memory_facade_bindings b JOIN memory_item_store_state s ON s.binding_id=b.id WHERE b.account_id=$2 AND b.revoked_at IS NULL AND s.fixture_only=$3")
            .bind(id).bind(a.scope.tenant_id).bind(self.context.fixture()).execute(&mut *a.tx).await?.rows_affected();
        let detail = json!({"model":model.model,"projects":projects});
        record(a, "index", "search", "started", detail).await?;
        Ok(true)
    }
}
