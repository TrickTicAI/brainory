//! Shared model admission for scoped rerank calls and learned serving fences.
use super::*;
use crate::memory::providers::rerank::{self, source};
use memory_protocol::memory::{
    jobs::{Purpose, Reference},
    providers::rerank::Selection,
    Mode,
};
pub(super) fn request(value: &Value) -> Result<()> {
    rerank::request(value).map(|_| ())
}
pub(super) fn response(input: &Value, value: &Value) -> Result<()> {
    rerank::response(input, value)
}
impl Providers {
    pub(in crate::memory) async fn rerank_current(&self, r: &Reference) -> Result<()> {
        self.rerank_current_in(&self.pool, r).await
    }
    pub(in crate::memory::providers::registry) async fn rerank_current_in(
        &self,
        db: impl sqlx::PgExecutor<'_>,
        r: &Reference,
    ) -> Result<()> {
        if !matches!(r.purpose, Purpose::Recall | Purpose::Replay) || r.fence.mode == Mode::Off {
            return Err(Error::Denied);
        }
        // Read-only polls never acquire the state lock while admission holds
        // assignment shares: revocation/erasure must be able to win, without
        // lock inversion against a settings mutation.
        // One snapshot checks the recall capability, its tenant and authority,
        // and every source incarnation. This also serves the dispatch polls.
        let live: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM memory_facade_grants g
                JOIN memory_item_store_state s ON s.binding_id=g.binding_id
                JOIN memory_facade_bindings b ON b.id=s.binding_id
                JOIN memory_facade_accounts a ON a.id=b.account_id
                JOIN memory_facade_authorities v ON v.id=a.authority_id
                WHERE g.binding_id=$1 AND g.actor_id=$2 AND g.revision=$3
                AND g.revoked_at IS NULL AND g.expires_at>clock_timestamp()
                AND security_authority_current(g.security_generation) AND 'recall'=ANY(g.capabilities)
                AND s.fixture_only=$10 AND s.restore_ready AND s.mode<>'off'
                AND s.policy_epochs=$4 AND s.permission_revision=$5 AND s.deletion_watermark=$6
                AND b.account_id=$11 AND b.revision=$7 AND v.id=$8 AND v.epoch=$9
                AND b.revoked_at IS NULL AND a.revoked_at IS NULL AND v.revoked_at IS NULL
            ) AND NOT EXISTS (
                SELECT 1 FROM jsonb_to_recordset($12::jsonb)
                    AS expected(id text, revision bigint, lineage uuid, incarnation uuid)
                WHERE NOT EXISTS (
                    SELECT 1 FROM memory_item_versions v
                    JOIN memory_item_sources s ON s.tenant_id=v.tenant_id AND s.item_id=v.id
                    WHERE v.tenant_id=$11 AND v.binding_id=$1 AND v.id=expected.id
                    AND v.revision=expected.revision AND v.lineage_id=expected.lineage
                    AND v.is_latest AND v.status='active' AND v.payload IS NOT NULL
                    AND s.incarnation_id=expected.incarnation AND s.payload IS NOT NULL
                    AND s.payload->>'deleted_at' IS NULL
                    AND coalesce(s.payload->>'revoked','false')<>'true'
                    AND coalesce(s.payload->'metadata'->>'revoked','false')<>'true'
                    AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f
                        WHERE f.tenant_id=v.tenant_id AND
                        (f.lineage_id=v.lineage_id OR f.source_incarnation=s.incarnation_id))
                )
            )",
        )
        .bind(r.scope.binding_id)
        .bind(r.scope.actor_id)
        .bind(r.scope.grant_revision)
        .bind(&r.fence.policy_epochs)
        .bind(r.fence.permission_revision)
        .bind(r.fence.deletion_watermark)
        .bind(r.scope.binding_revision)
        .bind(r.scope.authority_id)
        .bind(r.scope.authority_epoch)
        .bind(self.context.fixture())
        .bind(r.scope.tenant_id)
        .bind(serde_json::to_value(&r.sources)?)
        .fetch_one(db)
        .await?;
        if !live {
            return Err(Error::Cancelled);
        }
        Ok(())
    }
    pub(in crate::memory) async fn rerank_call(
        &self,
        r: &Reference,
        effect: Uuid,
        s: Surface,
        revision: i64,
        input: &Value,
    ) -> Result<Value> {
        if !matches!(s, Surface::Rerank | Surface::LearnedRerank) {
            return Err(Error::Invalid);
        }
        let mut a = self
            .store
            .access(&r.scope, &r.fence, "recall", false)
            .await?;
        let records = source::verified_records(
            &mut a,
            &r.sources,
            &Selection {
                workspace_id: r.workspace_id,
                observation_id: r.observation_id,
            },
        )
        .await?;
        let req = rerank::request(input)?;
        if crate::memory::domain::raw_secret_signal(&req.query).is_some() {
            return Err(Error::Denied);
        }
        let ids = r
            .sources
            .iter()
            .map(|s| s.id.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        if ids.len() != req.documents.len()
            || req.documents.iter().any(|d| !ids.contains(d.id.as_str()))
        {
            return Err(Error::Denied);
        }
        for d in &req.documents {
            let record = records
                .iter()
                .find(|record| record.id == d.id)
                .ok_or(Error::Denied)?;
            if d.text != source::text(record)
                && d.text != source::text_for_query(&req.query, record)
            {
                return Err(Error::Denied);
            }
        }
        if s == Surface::LearnedRerank {
            let context:Option<Value>=sqlx::query_scalar("SELECT e.context FROM memory_rerank_serving p JOIN memory_rerank_artifacts a ON a.id=p.artifact_id JOIN memory_rerank_exports e ON e.id=a.export_id WHERE p.binding_id=$1 AND a.state='ready' AND e.state='available'")
                .bind(r.scope.binding_id).fetch_optional(&mut *a.tx).await?.flatten();
            let context = context.ok_or(Error::Unavailable)?;
            source::verify(
                &mut a,
                &serde_json::from_value::<Vec<memory_protocol::memory::jobs::SourceRef>>(
                    context["sources"].clone(),
                )?,
                &serde_json::from_value(context["selection"].clone())?,
            )
            .await?;
        }
        a.release().await?;
        // `invoke` starts with `rerank_current`.
        self.invoke(
            &Permit {
                reference: r,
                effect_id: effect,
                internal: true,
            },
            s,
            revision,
            false,
            false,
            input,
        )
        .await
    }
    pub(in crate::memory) async fn rerank_selection(
        &self,
        a: &mut Access,
        s: Surface,
    ) -> Result<(i64, Model)> {
        let revision:Option<i64>=sqlx::query_scalar("SELECT active_revision FROM memory_provider_assignments WHERE binding_id=$1 AND surface=$2 FOR SHARE")
            .bind(a.scope.binding_id).bind(s.key()).fetch_optional(&mut *a.tx).await?;
        let revision = revision.ok_or(Error::Unavailable)?;
        let assignment = self
            .assignment_at(&mut a.tx, a.scope.binding_id, s, revision, false)
            .await?;
        self.validate_assignment(s, &assignment)?;
        let Assignment::Model { selection } = assignment else {
            return Err(Error::Unavailable);
        };
        if s == Surface::LearnedRerank {
            self.learned_live(&mut a.tx, a.scope.binding_id, &selection)
                .await?;
        }
        Ok((revision, *selection))
    }
    pub(in crate::memory) async fn learned_live(
        &self,
        tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
        binding: Uuid,
        model: &Model,
    ) -> Result<()> {
        let row:Option<(Value,Value)>=sqlx::query_as("SELECT a.model,e.context FROM memory_rerank_serving s JOIN memory_rerank_artifacts a ON a.id=s.artifact_id AND a.binding_id=s.binding_id JOIN memory_rerank_exports e ON e.id=a.export_id WHERE s.binding_id=$1 AND a.state='ready' AND e.state='available' AND e.context IS NOT NULL")
            .bind(binding).fetch_optional(&mut **tx).await?;
        let (actual, context) = row.ok_or(Error::Unavailable)?;
        if actual != serde_json::to_value(model)? {
            return Err(Error::Conflict);
        }
        let refs: Vec<memory_protocol::memory::jobs::SourceRef> =
            serde_json::from_value(context["sources"].clone())?;
        let erased:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE binding_id=$1 AND (lineage_id=ANY($2) OR source_incarnation=ANY($3)))")
            .bind(binding).bind(refs.iter().map(|s|s.lineage).collect::<Vec<_>>()).bind(refs.iter().map(|s|s.incarnation).collect::<Vec<_>>()).fetch_one(&mut **tx).await?;
        if erased {
            return Err(Error::Denied);
        }
        Ok(())
    }
    pub(in crate::memory) async fn validate_rerank_model(
        &self,
        a: &mut Access,
        s: Surface,
        m: &Model,
    ) -> Result<()> {
        self.validate_assignment(
            s,
            &Assignment::Model {
                selection: Box::new(m.clone()),
            },
        )?;
        if !self.account_live(&mut a.tx, a.scope.tenant_id, m).await? {
            return Err(Error::NotFound);
        }
        Ok(())
    }
    pub(in crate::memory::providers::registry) async fn learned_scope(
        &self,
        tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
        r: &Reference,
    ) -> Result<()> {
        let context:Option<Value>=sqlx::query_scalar("SELECT e.context FROM memory_rerank_serving s JOIN memory_rerank_artifacts a ON a.id=s.artifact_id JOIN memory_rerank_exports e ON e.id=a.export_id WHERE s.binding_id=$1 AND a.state='ready' AND e.state='available'")
            .bind(r.scope.binding_id).fetch_optional(&mut **tx).await?.flatten();
        let context = context.ok_or(Error::Unavailable)?;
        let old: memory_protocol::memory::Fence = serde_json::from_value(context["fence"].clone())?;
        if (old.permission_revision, old.deletion_watermark)
            != (r.fence.permission_revision, r.fence.deletion_watermark)
        {
            return Err(Error::Conflict);
        }
        let selection: Selection = serde_json::from_value(context["selection"].clone())?;
        if selection.workspace_id.is_some()
            && (selection.workspace_id != r.workspace_id
                || selection.observation_id != r.observation_id)
        {
            return Err(Error::Denied);
        }
        let refs: Vec<memory_protocol::memory::jobs::SourceRef> =
            serde_json::from_value(context["sources"].clone())?;
        for source in refs {
            let live:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_versions v JOIN memory_item_sources s ON s.tenant_id=v.tenant_id AND s.item_id=v.id WHERE v.tenant_id=$1 AND v.binding_id=$2 AND v.id=$3 AND v.revision=$4 AND v.lineage_id=$5 AND v.is_latest AND v.status='active' AND v.payload IS NOT NULL AND v.sensitivity=ANY($7) AND s.incarnation_id=$6 AND s.payload IS NOT NULL)")
                .bind(r.scope.tenant_id).bind(r.scope.binding_id).bind(source.id).bind(source.revision).bind(source.lineage).bind(source.incarnation).bind(&r.scope.sensitivities).fetch_one(&mut **tx).await?;
            if !live {
                return Err(Error::Denied);
            }
        }
        Ok(())
    }
}
