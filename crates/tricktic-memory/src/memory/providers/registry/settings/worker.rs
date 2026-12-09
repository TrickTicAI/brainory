//! Whether background jobs may call models (`memory_job_egress`), for every
//! project of the account. This route replaces direct edits of that table.
use super::*;

fn switch(on: i64, total: i64) -> api::Switch {
    if total > 0 && on == total {
        api::Switch::On
    } else if on == 0 {
        api::Switch::Off
    } else {
        api::Switch::Mixed
    }
}

impl Providers {
    pub(super) async fn worker(&self, a: &mut Access) -> Result<api::Worker> {
        let (total, models, cloud, revision): (i64, i64, i64, i64) = sqlx::query_as("SELECT count(*),count(*) FILTER (WHERE e.model_allowed),count(*) FILTER (WHERE e.model_allowed AND e.cloud_allowed),coalesce(sum(e.revision),0)::bigint FROM memory_facade_bindings b JOIN memory_item_store_state s ON s.binding_id=b.id LEFT JOIN memory_job_egress e ON e.binding_id=b.id WHERE b.account_id=$1 AND b.revoked_at IS NULL AND s.fixture_only=$2")
            .bind(a.scope.tenant_id).bind(self.context.fixture()).fetch_one(&mut *a.tx).await?;
        Ok(api::Worker {
            revision,
            models: switch(models, total),
            cloud: switch(cloud, total),
            projects: api::WorkerProjects {
                total,
                models_on: models,
                cloud_on: cloud,
            },
        })
    }
    pub(super) async fn worker_view(&self, a: &mut Access) -> Result<api::WorkerView> {
        Ok(api::WorkerView {
            contract: CONTRACT.into(),
            worker: self.worker(a).await?,
            message: "Background jobs call models only where this is on. Turning it off cancels queued model work; new projects copy the global setting.".into(),
        })
    }
    /// Opens or closes worker model access for the account's projects.
    /// Closing cancels their queued model work (the egress revision changes).
    pub(super) async fn set_worker(
        &self,
        a: &mut Access,
        expected: i64,
        body: api::SetWorker,
    ) -> Result<()> {
        if (body.cloud && !body.models) || body.only.as_ref().is_some_and(|o| o.len() > 1000) {
            return Err(Error::Invalid);
        }
        // One writer per account, so the revision check and the change agree.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,24031))")
            .bind(a.scope.tenant_id.to_string())
            .execute(&mut *a.tx)
            .await?;
        if self.worker(a).await?.revision != expected {
            return Err(Error::Conflict);
        }
        // EX-65: the account's capture policy limits where models may run.
        let (models, cloud) =
            crate::memory::service::location_ceiling(&mut a.tx, a.scope.tenant_id).await?;
        if (body.models && !models) || (body.cloud && !cloud) {
            return Err(Error::Denied);
        }
        // Unchanged rows are not rewritten: an update would bump their
        // revision and cancel their running work for nothing.
        let changed = sqlx::query("INSERT INTO memory_job_egress(binding_id,model_allowed,cloud_allowed) SELECT b.id,$3,$4 FROM memory_facade_bindings b JOIN memory_item_store_state s ON s.binding_id=b.id WHERE b.account_id=$1 AND b.revoked_at IS NULL AND s.fixture_only=$2 AND ($5::uuid[] IS NULL OR b.id=ANY($5)) ON CONFLICT(binding_id) DO UPDATE SET model_allowed=excluded.model_allowed,cloud_allowed=excluded.cloud_allowed WHERE (memory_job_egress.model_allowed,memory_job_egress.cloud_allowed) IS DISTINCT FROM (excluded.model_allowed,excluded.cloud_allowed)")
            .bind(a.scope.tenant_id).bind(self.context.fixture()).bind(body.models).bind(body.cloud).bind(&body.only).execute(&mut *a.tx).await?.rows_affected();
        let detail = json!({"models":body.models,"cloud":body.cloud,"projects_changed":changed,
            "limited":body.only.is_some()});
        record(
            a,
            "worker",
            "all",
            if body.models { "opened" } else { "closed" },
            detail,
        )
        .await
    }
}
