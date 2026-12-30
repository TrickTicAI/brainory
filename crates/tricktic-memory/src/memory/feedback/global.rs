//! A project handoff may grade an explicitly delivered owner preference. The
//! delivery's own authenticated global Scope/Fence remains a second authority.
use super::*;
use crate::memory::{domain::Version, jobs, ports::Sources};
use memory_protocol::memory::{
    jobs::{Reference, SourceRef},
    retrieval::Snapshot,
};
use sqlx::{Postgres, Transaction};

pub(in crate::memory) const FAMILY: &str = "usefulness_global";

pub(super) async fn item(
    tx: &mut Transaction<'static, Postgres>,
    project: &Scope,
    receipt: Uuid,
    id: &str,
    revision: i64,
) -> Result<(Scope, Version)> {
    if project.scope_type != "project" {
        return Err(Error::Denied);
    }
    let snapshot: Value = sqlx::query_scalar("SELECT r.snapshot FROM memory_retrieval_receipts r JOIN memory_facade_bindings b ON b.id=r.binding_id WHERE r.id=$1 AND b.account_id=$2 AND b.scope_type='global_user' AND b.upstream_project_id=$3 AND r.actor_id=$4 AND r.session_id IS NOT NULL AND r.purpose='recall' AND r.learning_allowed AND NOT r.withheld AND NOT r.invalidated AND r.snapshot IS NOT NULL AND memory_output_items(r) @> $5")
        .bind(receipt).bind(project.tenant_id).bind(&project.upstream_owner_id).bind(project.actor_id)
        .bind(json!([{"id":id,"revision":revision}])).fetch_optional(&mut **tx).await?.ok_or(Error::Denied)?;
    let snapshot: Snapshot = serde_json::from_value(snapshot)?;
    let s = snapshot.scope;
    if s.tenant_id != project.tenant_id
        || s.actor_id != project.actor_id
        || s.authority_id != project.authority_id
        || s.authority_epoch != project.authority_epoch
        || s.installation_id != project.installation_id
        || s.scope_type != "global_user"
        || s.upstream_owner_id != project.upstream_owner_id
        || s.upstream_project_id != project.upstream_owner_id
        || s.repository_id.is_some()
    {
        return Err(Error::Denied);
    }
    let fixture: bool =
        sqlx::query_scalar("SELECT fixture_only FROM memory_item_store_state WHERE binding_id=$1")
            .bind(project.binding_id)
            .fetch_one(&mut **tx)
            .await?;
    crate::memory::store::items::validate_secondary_learning(tx, &s, &snapshot.policy, fixture)
        .await?;
    let payload: Value = sqlx::query_scalar("SELECT v.payload FROM memory_item_versions v JOIN memory_retrieval_receipts r ON r.id=$1 AND r.binding_id=v.binding_id WHERE v.tenant_id=$2 AND v.binding_id=$3 AND v.id=$4 AND v.revision=$5 AND v.is_latest AND v.status='active' AND v.recorded_until IS NULL AND v.payload IS NOT NULL AND v.sensitivity=ANY($6) AND v.sensitivity=ANY($7) AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=v.tenant_id AND e.lineage_id=v.lineage_id) AND NOT EXISTS(SELECT 1 FROM memory_capture_sources c JOIN memory_facade_bindings b ON b.id=c.binding_id WHERE b.account_id=$2 AND c.actor_id=r.actor_id AND c.session_id=r.session_id AND (c.erased OR c.internal OR c.excluded))")
        .bind(receipt).bind(s.tenant_id).bind(s.binding_id).bind(id).bind(revision).bind(&s.sensitivities).bind(&project.sensitivities)
        .fetch_optional(&mut **tx).await?.ok_or(Error::Denied)?;
    let record: Record = serde_json::from_value(payload)?;
    if record.scope_type != s.scope_type
        || record.scope_id != s.upstream_project_id
        || record.applicability != crate::memory::domain::Applicability::OwnerPreference
        || record.deleted_at.is_some()
    {
        return Err(Error::Denied);
    }
    let sources: Vec<Value> = sqlx::query_scalar("SELECT payload FROM memory_item_sources src WHERE tenant_id=$1 AND item_id=$2 AND payload IS NOT NULL AND coalesce(payload->>'revoked','false')<>'true' AND coalesce(payload->'metadata'->>'revoked','false')<>'true' AND payload->>'deleted_at' IS NULL AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=src.tenant_id AND e.source_incarnation=src.incarnation_id) ORDER BY id")
        .bind(s.tenant_id).bind(id).fetch_all(&mut **tx).await?;
    let sources = sources
        .into_iter()
        .map(serde_json::from_value)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if sources.is_empty() {
        return Err(Error::Denied);
    }
    Ok((
        s,
        Version {
            record,
            sources,
            recorded_until: None,
            successor_id: None,
        },
    ))
}

pub(in crate::memory) struct GlobalSources {
    pub cloud: bool,
}
#[async_trait::async_trait]
impl Sources for GlobalSources {
    async fn validate(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        r: &Reference,
        source: &SourceRef,
    ) -> jobs::Result<()> {
        // Source IDs are exact receipts; the queued pair binds the item and the
        // project handoff. This port cannot be used as a general global reader.
        let receipt: Uuid = source.id.parse().map_err(|_| jobs::Error::Invalid)?;
        let row: (String, i64, Uuid) = sqlx::query_as("SELECT q.item_id,q.item_revision,q.handoff_id FROM memory_feedback_judge_queue q JOIN memory_capture_handoffs h ON h.id=q.handoff_id JOIN memory_capture_sources c ON c.id=h.source_id JOIN memory_retrieval_receipts rr ON rr.id=q.receipt_id AND c.session_id IN (SELECT x.session_id FROM memory_receipt_sessions(rr) x) AND rr.actor_id=c.actor_id WHERE h.phase='final' AND h.created_at>rr.created_at AND q.receipt_id=$1 AND q.item_id IN (SELECT id FROM memory_item_versions WHERE tenant_id=$2 AND lineage_id=$3) AND c.binding_id=$4 AND c.actor_id=$5 AND q.item_revision=$6")
            .bind(receipt).bind(r.scope.tenant_id).bind(source.lineage).bind(r.scope.binding_id).bind(r.scope.actor_id).bind(source.revision)
            .fetch_optional(&mut **tx).await?.ok_or(jobs::Error::Denied)?;
        if !r
            .sources
            .iter()
            .any(|s| s.family == "capture" && s.id == row.2.to_string())
        {
            return Err(jobs::Error::Denied);
        }
        let (s, v) = item(tx, &r.scope, receipt, &row.0, row.1).await?;
        let allowed: bool = sqlx::query_scalar("SELECT model_allowed AND (NOT $2 OR cloud_allowed) FROM memory_job_egress WHERE binding_id=$1 FOR SHARE")
            .bind(s.binding_id).bind(self.cloud).fetch_optional(&mut **tx).await?.unwrap_or(false);
        if !allowed {
            return Err(jobs::Error::Denied);
        }
        if v.record.lineage_id != source.lineage
            || !v
                .sources
                .iter()
                .any(|s| s.incarnation_id == source.incarnation)
        {
            return Err(jobs::Error::Denied);
        }
        Ok(())
    }
}
