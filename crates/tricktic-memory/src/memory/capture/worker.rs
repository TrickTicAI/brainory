//! Source validation for subsequent consolidation/replay leaves. Capture itself
//! commits synchronously; unimplemented processing handlers remain unavailable.
use super::*;
use crate::memory::{jobs, ports::Sources};
use memory_protocol::memory::jobs::{Reference, SourceRef};
use sqlx::{Postgres, Transaction};
pub struct CaptureSources;
#[async_trait::async_trait]
impl Sources for CaptureSources {
    async fn validate(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        r: &Reference,
        source: &SourceRef,
    ) -> jobs::Result<()> {
        let id = source
            .id
            .parse::<Uuid>()
            .map_err(|_| jobs::Error::Invalid)?;
        let row=sqlx::query("SELECT s.observation,h.observation AS admitted FROM memory_capture_sources s JOIN memory_capture_handoffs h ON h.source_id=s.id WHERE h.id=$1 AND s.binding_id=$2 AND s.actor_id=$3 AND s.lineage=$4 AND s.incarnation=$5 AND NOT s.erased AND NOT s.internal AND NOT s.excluded AND h.payload IS NOT NULL FOR SHARE OF s,h")
            .bind(id).bind(r.scope.binding_id).bind(r.scope.actor_id).bind(source.lineage).bind(source.incarnation).fetch_optional(&mut **tx).await?.ok_or(jobs::Error::Denied)?;
        let admitted: Value = row.try_get("admitted")?;
        let app = applicability(admitted.clone())?;
        if let crate::memory::domain::Applicability::BusinessContext { scope } = &app {
            if r.scope.scope_type != "business_context"
                || r.scope.repository_id.is_some()
                || r.workspace_id.is_some()
                || r.observation_id.is_some()
                || scope.context_id.0.to_string() != r.scope.upstream_project_id
                || scope.source_incarnation_id != source.incarnation
                || !scope.revision_known()
                || source.revision != 1
                || row.try_get::<Value, _>("observation")? != admitted
            {
                return Err(jobs::Error::Denied);
            }
            crate::memory::store::business_context::integration::validate_source(
                tx, &r.scope, scope,
            )
            .await?;
            return Ok(());
        }
        let crate::memory::domain::Applicability::Workspace { observation } = app else {
            return Err(jobs::Error::Denied);
        };
        if source.revision != 1
            || Some(observation.repository_id) != super::capture_repository(&r.scope)
            || Some(observation.workspace_id) != r.workspace_id
            || Some(observation.id) != r.observation_id
            || row.try_get::<Value, _>("observation")? != serde_json::to_value(observation)?
        {
            return Err(jobs::Error::Denied);
        }
        Ok(())
    }
}
