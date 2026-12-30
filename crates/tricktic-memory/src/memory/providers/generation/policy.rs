//! Locks are held for admission/commit, never a two-minute network call.
use super::*;
use crate::memory::{
    domain::{self, Record},
    ports::{Permit, Sources},
};
use memory_protocol::{
    memory::{jobs::Purpose, Scope},
    Uuid,
};
use sqlx::{Postgres, Transaction};
pub(crate) type Snapshots = Vec<(Uuid, i64, Value)>;
impl Providers {
    pub(in crate::memory::providers) async fn generation_current(
        &self,
        p: &Permit<'_>,
    ) -> Result<()> {
        if !p.internal {
            return Err(Error::Denied);
        }
        if p.reference.purpose == Purpose::Setup && p.reference.sources.is_empty() {
            return Ok(());
        }
        if p.reference.purpose != Purpose::Learning
            || p.reference.fence.mode != memory_protocol::memory::Mode::Learn
            || p.reference.fence.paused
            || p.reference.sources.is_empty()
        {
            return Err(Error::Denied);
        }
        let r = p.reference;
        // access verifies the complete authenticated scope and fence. Pick an
        // existing read permission; this never adds a capability to the actor.
        let capability = r
            .scope
            .capabilities
            .iter()
            .find(|c| {
                matches!(
                    c.as_str(),
                    "remember" | "memory.manage_content" | "memory.inspect" | "recall"
                )
            })
            .ok_or(Error::Denied)?;
        let mut a = self
            .store
            .access(&r.scope, &r.fence, capability, false)
            .await?;
        a.learning()?;
        let selection = domain::policy::Selection {
            business_context_id: crate::memory::domain::policy::business_context(&r.scope),
            workspace_id: r.workspace_id,
            observation_id: r.observation_id,
            include_historical_workspaces: false,
        };
        for source in &r.sources {
            let erased:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1 AND (lineage_id=$2 OR source_incarnation=$3))")
                .bind(r.scope.tenant_id).bind(source.lineage).bind(source.incarnation).fetch_one(&mut *a.tx).await?;
            if erased {
                return Err(Error::Cancelled);
            }
            if source.family != "items" {
                let port = self
                    .generation_sources
                    .get(&source.family)
                    .ok_or(Error::Unavailable)?;
                port.validate(&mut a.tx, r, source)
                    .await
                    .map_err(|_| Error::Cancelled)?;
                continue;
            }
            let stored = a.stored(&source.id).await?;
            let record: Record = serde_json::from_value(stored.payload)?;
            a.authorize_record(&record)?;
            if let domain::Applicability::BusinessContext { scope } = &record.applicability {
                a.business_source(scope).await?;
            }
            if stored.recorded_until.is_some()
                || record.revision != source.revision
                || record.lineage_id != source.lineage
                || record.status != "active"
                || record.deleted_at.is_some()
                || !domain::policy::applicable(&record, &selection)
            {
                return Err(Error::Cancelled);
            }
            let live:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_sources WHERE tenant_id=$1 AND item_id=$2 AND incarnation_id=$3 AND payload IS NOT NULL AND coalesce(payload->>'revoked','false')<>'true' AND coalesce(payload->'metadata'->>'revoked','false')<>'true' AND payload->>'deleted_at' IS NULL)")
                .bind(r.scope.tenant_id).bind(&source.id).bind(source.incarnation).fetch_one(&mut *a.tx).await?;
            if !live {
                return Err(Error::Cancelled);
            }
        }
        a.commit().await?;
        Ok(())
    }
    /// Composition must register each external source family before use.
    pub fn with_generation_sources(
        mut self,
        sources: std::collections::BTreeMap<String, Arc<dyn Sources>>,
    ) -> Self {
        self.generation_sources = Arc::new(sources);
        self
    }
    pub(in crate::memory::providers) async fn generation_configuration(
        &self,
        scope: &Scope,
        surface: Surface,
        revision: i64,
        model: &Model,
        snapshots: &Snapshots,
    ) -> Result<Transaction<'static, Postgres>> {
        let mut tx = self.pool.begin().await?;
        // Locked in the one order of `registry::policy::shared`.
        let mut ordered: Vec<_> = snapshots.iter().collect();
        ordered.sort_unstable_by_key(|(id, _, _)| (*id != scope.tenant_id, *id));
        for (id, expected, policy) in ordered {
            let row:Option<(i64,Value)>=sqlx::query_as("SELECT revision,policy FROM memory_provider_policies WHERE tenant_id=$1 AND scope_id=$2 FOR SHARE")
                .bind(scope.tenant_id).bind(id).fetch_optional(&mut *tx).await?;
            if row.as_ref() != Some(&(*expected, policy.clone())) {
                return Err(Error::Cancelled);
            }
        }
        let assignment = self
            .assignment_at(&mut tx, scope.binding_id, surface, revision, false)
            .await?;
        self.generation_selection_current(&mut tx, scope, surface, &assignment, model)
            .await?;
        self.validate_assignment(surface, &assignment)?;
        self.independent_assignment(&mut tx, scope.binding_id, surface, model)
            .await?;
        for (binding, _, _) in snapshots {
            if *binding != scope.tenant_id && *binding != scope.binding_id {
                self.independent_assignment(&mut tx, *binding, surface, model)
                    .await?;
            }
        }
        if !self.account_live(&mut tx, scope.tenant_id, model).await? {
            return Err(Error::Cancelled);
        }
        Ok(tx)
    }
}
