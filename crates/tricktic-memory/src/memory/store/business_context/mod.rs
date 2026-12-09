//! Storage/grant boundary for C, on the existing memory authority. This leaf
//! owns no corpus, index, cache or erasure ledger and enables no public route.
use crate::memory::store::items::{Error, Result};
use memory_protocol::{
    memory::{business_context::*, Fence, Mode, Scope},
    Uuid,
};
use sqlx::{PgPool, Postgres, Row, Transaction};
pub(in crate::memory) mod integration;

pub struct BusinessAccess {
    tx: Transaction<'static, Postgres>,
    scope: Scope,
    source: BusinessApplicability,
    pub fence: Fence,
    pub effective_mode: Mode,
}
impl BusinessAccess {
    /// `scope` must come from the authenticated memory adapter, never browser
    /// JSON. Re-resolve exact ownership, generations and deletion fences under
    /// row locks. A saved business role alone cannot negotiate memory support.
    pub async fn resolve(
        pool: &PgPool,
        scope: &Scope,
        source: &BusinessApplicability,
        expected: &Fence,
        policies: &[Mode],
        capture: bool,
    ) -> Result<Self> {
        source.validate().map_err(|_| Error::Invalid)?;
        if scope.scope_type != "business_context"
            || scope.repository_id.is_some()
            || scope.upstream_project_id != source.context_id.0.to_string()
        {
            return Err(Error::NotFound);
        }
        let mut tx = pool.begin().await?;
        let row=sqlx::query("SELECT c.user_id,c.customer_id,c.revision AS context_revision,cg.revision AS context_grant_revision,cg.capabilities AS context_capabilities,b.revision AS binding_revision,a.upstream_owner_id,v.installation_id,v.id AS authority_id,v.epoch,g.revision AS grant_revision,g.capabilities,g.sensitivities,g.actor_kind,g.read_only,s.policy_epochs,s.permission_revision,s.deletion_watermark,s.mode,s.paused,s.restore_ready FROM memory_facade_bindings b JOIN memory_facade_accounts a ON a.id=b.account_id JOIN memory_facade_authorities v ON v.id=a.authority_id JOIN memory_facade_grants g ON g.binding_id=b.id JOIN specialist_contexts c ON c.id=b.business_context_id JOIN specialist_context_grants cg ON cg.context_id=c.id AND cg.operator_id=c.operator_id JOIN operators o ON o.id=c.operator_id LEFT JOIN hosted_customers hc ON hc.customer_id=c.customer_id JOIN memory_item_store_state s ON s.binding_id=b.id WHERE b.id=$1 AND a.id=$2 AND g.actor_id=$3 AND c.id=$4 AND a.user_id=c.user_id AND a.customer_id IS NOT DISTINCT FROM c.customer_id AND b.scope_type='business_context' AND b.repository_id IS NULL AND b.upstream_project_id=c.id::text AND NOT c.archived AND NOT cg.revoked AND o.disabled_at IS NULL AND (hc.customer_id IS NULL OR hc.status='active') AND a.revoked_at IS NULL AND b.revoked_at IS NULL AND v.revoked_at IS NULL AND g.revoked_at IS NULL AND g.expires_at>clock_timestamp() AND security_authority_current(g.security_generation) AND security_authority_current(cg.security_generation) FOR UPDATE OF s FOR SHARE OF c,cg,o,a,b,v,g")
            .bind(scope.binding_id).bind(scope.tenant_id).bind(scope.actor_id).bind(source.context_id.0)
            .fetch_optional(&mut *tx).await?.ok_or(Error::NotFound)?;
        if source.owner_id != row.get::<Uuid, _>("user_id")
            || source.customer_id != row.get::<Option<Uuid>, _>("customer_id")
            || source.context_revision != row.get::<i64, _>("context_revision")
            || source.grant_revision != row.get::<i64, _>("context_grant_revision")
        {
            return Err(Error::Conflict);
        }
        let actor = if row.get::<String, _>("actor_kind") == "owner" {
            memory_protocol::memory::ActorKind::Owner
        } else {
            memory_protocol::memory::ActorKind::Agent
        };
        if scope.binding_revision != row.get::<i64, _>("binding_revision")
            || scope.grant_revision != row.get::<i64, _>("grant_revision")
            || scope.installation_id != row.get::<Uuid, _>("installation_id")
            || scope.authority_id != row.get::<Uuid, _>("authority_id")
            || scope.authority_epoch != row.get::<i64, _>("epoch")
            || scope.upstream_owner_id != row.get::<String, _>("upstream_owner_id")
            || scope.capabilities != row.get::<Vec<String>, _>("capabilities")
            || scope.sensitivities != row.get::<Vec<String>, _>("sensitivities")
            || scope.read_only != row.get::<bool, _>("read_only")
            || scope.actor_kind != actor
        {
            return Err(Error::Conflict);
        }
        let context_caps: Vec<memory_protocol::specialists::Capability> =
            serde_json::from_value(row.get("context_capabilities")).map_err(|_| Error::Invalid)?;
        let needed = if capture {
            memory_protocol::specialists::Capability::MemoryCapture
        } else {
            memory_protocol::specialists::Capability::MemoryRead
        };
        if !context_caps.contains(&needed)
            || !scope
                .capabilities
                .iter()
                .any(|c| c == if capture { "remember" } else { "recall" })
            || (capture && scope.read_only)
        {
            return Err(Error::Denied);
        }
        let mut next: Option<Uuid> =
            sqlx::query_scalar("SELECT parent_id FROM specialist_contexts WHERE id=$1")
                .bind(source.context_id.0)
                .fetch_one(&mut *tx)
                .await?;
        let mut seen = vec![source.context_id.0];
        while let Some(id) = next {
            if seen.len() >= 32 || seen.contains(&id) {
                return Err(Error::Denied);
            }
            seen.push(id);
            let ancestor=sqlx::query("SELECT c.parent_id,g.capabilities FROM specialist_contexts c JOIN specialist_context_grants g ON g.context_id=c.id AND g.operator_id=c.operator_id WHERE c.id=$1 AND c.user_id=$2 AND c.customer_id IS NOT DISTINCT FROM $3 AND NOT c.archived AND NOT g.revoked AND security_authority_current(g.security_generation) FOR SHARE OF c,g")
                .bind(id).bind(source.owner_id).bind(source.customer_id).fetch_optional(&mut *tx).await?.ok_or(Error::NotFound)?;
            let capabilities: Vec<memory_protocol::specialists::Capability> =
                serde_json::from_value(ancestor.get("capabilities")).map_err(|_| Error::Invalid)?;
            if !capabilities.contains(&needed) {
                return Err(Error::Denied);
            }
            next = ancestor.get("parent_id");
        }
        let mode = match row.get::<String, _>("mode").as_str() {
            "learn" => Mode::Learn,
            "off" => Mode::Off,
            _ => Mode::ReadOnly,
        };
        let fence = Fence {
            policy_epochs: row.get("policy_epochs"),
            permission_revision: row.get("permission_revision"),
            deletion_watermark: row.get("deletion_watermark"),
            mode: mode.clone(),
            paused: row.get("paused"),
        };
        if &fence != expected {
            return Err(Error::Conflict);
        }
        if !row.get::<bool, _>("restore_ready") {
            return Err(Error::Unavailable);
        }
        let mut modes = policies.to_vec();
        modes.push(mode);
        let effective_mode = if policies.is_empty() {
            Mode::Off
        } else {
            intersect_modes(&modes)
        };
        if fence.paused || effective_mode == Mode::Off || (capture && effective_mode != Mode::Learn)
        {
            return Err(Error::Denied);
        }
        if !source.revision_known() {
            return Err(Error::Unavailable);
        }
        let mut access = Self {
            tx,
            scope: scope.clone(),
            source: source.clone(),
            fence,
            effective_mode,
        };
        access.check_source().await?;
        Ok(access)
    }
    async fn check_source(&mut self) -> Result<()> {
        // The caller holds the existing store-state lock across use/commit.
        // This query is also run just before delivery so restored/erased sources
        // cannot be treated as fresh business facts.
        let erased:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1 AND source_incarnation=$2)")
            .bind(self.scope.tenant_id).bind(self.source.source_incarnation_id).fetch_one(&mut *self.tx).await?;
        if erased {
            return Err(Error::NotFound);
        }
        Ok(())
    }
    pub async fn commit(mut self) -> Result<()> {
        let live:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_facade_grants WHERE binding_id=$1 AND actor_id=$2 AND revision=$3 AND expires_at>clock_timestamp() AND revoked_at IS NULL AND security_authority_current(security_generation))")
            .bind(self.scope.binding_id).bind(self.scope.actor_id).bind(self.scope.grant_revision).fetch_one(&mut *self.tx).await?;
        if !live {
            return Err(Error::Denied);
        }
        self.check_source().await?;
        self.tx.commit().await?;
        Ok(())
    }
}
