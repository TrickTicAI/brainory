//! Sleep-time reflection is partitioned by exact applicability, not owner-wide
//! relabeling of workspace evidence. Five fresh accepted items, 24h debounce,
//! at most 30 sampled inputs. An empty result consumes its successful window.
use super::consolidation::{source, Consolidation, Options};
use crate::memory::{domain::Applicability, jobs};
use memory_protocol::{memory::jobs::Reference, Uuid};
use time::OffsetDateTime;
impl Consolidation {
    pub async fn schedule_reflection(&self, r: Reference) -> jobs::Result<Option<Uuid>> {
        if r.purpose != memory_protocol::memory::jobs::Purpose::Learning {
            return Err(jobs::Error::Denied);
        }
        let mut a = self
            .store
            .access(&r.scope, &r.fence, "remember", true)
            .await?;
        a.learning()?;
        let snapshot = source::load(&mut a.tx, &r, &Options::default(), true).await?;
        let app_id = match &snapshot.applicability {
            Applicability::Workspace { observation } => observation.workspace_id,
            _ => r.scope.binding_id,
        };
        let window:Option<(Uuid,OffsetDateTime,OffsetDateTime,String)>=sqlx::query_as("SELECT w.job_id,w.new_items_at,w.reserved_at,j.state FROM memory_reflection_windows w JOIN memory_jobs j ON j.id=w.job_id WHERE w.binding_id=$1 AND w.applicability_id=$2 FOR UPDATE OF w")
            .bind(r.scope.binding_id).bind(app_id).fetch_optional(&mut *a.tx).await?;
        if window.as_ref().is_some_and(|(_, _, at, state)| {
            ["queued", "running", "failed"].contains(&state.as_str())
                || (*at > OffsetDateTime::now_utc() - time::Duration::hours(24)
                    && state != "cancelled")
        }) {
            return Ok(None);
        }
        let cutoff = window
            .as_ref()
            .filter(|(_, _, _, state)| state == "succeeded")
            .map(|(_, t, _, _)| *t);
        let ids = r.sources.iter().map(|s| s.id.clone()).collect::<Vec<_>>();
        let (newest,count):(Option<OffsetDateTime>,i64)=sqlx::query_as("SELECT max(created_at),count(*) FILTER(WHERE $3::timestamptz IS NULL OR created_at>$3) FROM memory_item_versions WHERE binding_id=$1 AND id=ANY($2) AND is_latest AND status='active'")
            .bind(r.scope.binding_id).bind(ids).bind(cutoff).fetch_one(&mut *a.tx).await?;
        if count < 5 {
            return Ok(None);
        }
        let max: i32 = sqlx::query_scalar(
            "SELECT max_pending FROM memory_job_limits WHERE singleton FOR UPDATE",
        )
        .fetch_one(&mut *a.tx)
        .await?;
        let pending:i64=sqlx::query_scalar("SELECT count(*) FROM memory_jobs WHERE state IN ('queued','running','failed') AND payload IS NOT NULL").fetch_one(&mut *a.tx).await?;
        if pending >= i64::from(max) {
            return Err(jobs::Error::Backpressure);
        }
        let job = Uuid::new_v4();
        let key = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_jobs(id,binding_id,actor_id,kind,version,request_key,reference,payload,lineages,incarnations,state) VALUES($1,$2,$3,'memory.reflect',1,$4,$5,$6,$7,$8,'queued')")
            .bind(job).bind(r.scope.binding_id).bind(r.scope.actor_id).bind(key).bind(serde_json::to_value(&r)?).bind(serde_json::to_value(Options::default())?).bind(r.sources.iter().map(|s|s.lineage).collect::<Vec<_>>()).bind(r.sources.iter().map(|s|s.incarnation).collect::<Vec<_>>()).execute(&mut *a.tx).await?;
        sqlx::query("INSERT INTO memory_reflection_windows(binding_id,applicability_id,job_id,new_items_at) VALUES($1,$2,$3,$4) ON CONFLICT(binding_id,applicability_id) DO UPDATE SET job_id=excluded.job_id,new_items_at=excluded.new_items_at,reserved_at=clock_timestamp()")
            .bind(r.scope.binding_id).bind(app_id).bind(job).bind(newest.ok_or(jobs::Error::Invalid)?).execute(&mut *a.tx).await?;
        a.commit().await?;
        Ok(Some(job))
    }
}
