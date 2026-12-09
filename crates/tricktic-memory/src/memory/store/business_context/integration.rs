//! Shared item access: business policy runs in the existing state transaction.
use crate::memory::store::items::{Access, Error, ItemStore, Result};
use memory_protocol::{
    memory::{business_context::*, ActorKind, Fence, Mode, Scope},
    specialists::{Capability, EffectiveConfiguration},
    Uuid,
};
use serde_json::Value;
use sqlx::{Postgres, Row, Transaction};

#[derive(Clone)]
pub(in crate::memory) struct Authority {
    pub owner: Uuid,
    pub operator: Uuid,
    pub customer: Option<Uuid>,
    pub context_revision: i64,
    pub grant_revision: i64,
    pub mode: Mode,
    pub capture_allowed: bool,
    pub runtime: Option<memory_protocol::specialists::RuntimeBinding>,
}
impl Authority {
    pub(in crate::memory) fn attestation_matches(&self, source: &BusinessApplicability) -> bool {
        match source.attestation {
            BusinessAttestation::OwnerImport { operator_id } => operator_id == self.operator,
            BusinessAttestation::Connector {
                connector_id,
                generation,
            } => self.runtime.as_ref().is_some_and(|r| {
                r.connector_id == connector_id && r.connector_generation == generation
            }),
        }
    }
}

impl ItemStore {
    /// Only Registry's authenticated effective configuration may call this.
    /// No browser/agent dispatch accepts configuration or native proof as grants.
    pub async fn enroll_business(
        &self,
        scope: &Scope,
        fence: &Fence,
        config: &EffectiveConfiguration,
        native: &NativeMemoryCoverage,
    ) -> Result<()> {
        native.validate().map_err(|_| Error::Invalid)?;
        if scope.scope_type != "business_context"
            || scope.repository_id.is_some()
            || scope.upstream_project_id != config.context_id.0.to_string()
            || scope.actor_kind != ActorKind::Owner
        {
            return Err(Error::Denied);
        }
        let mut a = self
            .access_base(scope, fence, "memory.manage_clients", true)
            .await?;
        let live: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_facade_accounts a JOIN specialist_contexts c ON c.user_id=a.user_id AND c.customer_id IS NOT DISTINCT FROM a.customer_id JOIN specialist_context_grants g ON g.context_id=c.id AND g.operator_id=c.operator_id JOIN specialists s ON s.context_id=c.id JOIN specialist_config_versions v ON v.specialist_id=s.id AND v.id=s.current_version_id WHERE a.id=$1 AND c.id=$2 AND c.user_id=$3 AND c.customer_id IS NOT DISTINCT FROM $4 AND c.revision=$5 AND g.revision=$6 AND NOT c.archived AND NOT g.revoked AND security_authority_current(g.security_generation) AND s.id=$7 AND NOT s.archived AND v.id=$8 AND v.revision=$9)")
            .bind(scope.tenant_id).bind(config.context_id.0).bind(config.owner_id).bind(config.customer_id)
            .bind(config.context_revision).bind(config.context_grant_revision).bind(config.specialist_id.0)
            .bind(config.config_version_id.0).bind(config.config_revision).fetch_one(&mut *a.tx).await?;
        if !live {
            return Err(Error::Denied);
        }
        sqlx::query("INSERT INTO memory_business_enrollments(binding_id,actor_id,specialist_id,config_version_id,config_revision,context_revision,grant_revision,mode,capabilities,native_coverage,runtime) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) ON CONFLICT(binding_id,actor_id) DO UPDATE SET specialist_id=excluded.specialist_id,config_version_id=excluded.config_version_id,config_revision=excluded.config_revision,context_revision=excluded.context_revision,grant_revision=excluded.grant_revision,mode=excluded.mode,capabilities=excluded.capabilities,native_coverage=excluded.native_coverage,runtime=excluded.runtime")
            .bind(scope.binding_id).bind(scope.actor_id).bind(config.specialist_id.0).bind(config.config_version_id.0)
            .bind(config.config_revision).bind(config.context_revision).bind(config.context_grant_revision)
            .bind(serde_json::to_value(&config.config.memory_mode)?.as_str().ok_or(Error::Invalid)?)
            .bind(serde_json::to_value(&config.allowed_capabilities)?).bind(serde_json::to_value(native)?)
            .bind(serde_json::to_value(&config.config.runtime)?)
            .execute(&mut *a.tx).await?;
        // Lock the current context/configuration and ancestry through delivery;
        // a configuration save between the first read and this insert loses.
        resolve(&mut a.tx, scope, "memory.manage_clients", true).await?;
        a.commit().await
    }
}

pub(in crate::memory) async fn resolve(
    tx: &mut Transaction<'static, Postgres>,
    s: &Scope,
    capability: &str,
    write: bool,
) -> Result<Authority> {
    if s.repository_id.is_some() {
        return Err(Error::Denied);
    }
    let row = sqlx::query("SELECT c.id,c.user_id,c.customer_id,c.operator_id,c.parent_id,c.revision,g.revision AS grant_revision,g.capabilities AS context_capabilities,e.mode,e.capabilities,e.runtime FROM memory_business_enrollments e JOIN memory_facade_bindings b ON b.id=e.binding_id JOIN memory_facade_accounts a ON a.id=b.account_id JOIN specialist_contexts c ON c.id=b.business_context_id JOIN specialist_context_grants g ON g.context_id=c.id AND g.operator_id=c.operator_id JOIN operators o ON o.id=c.operator_id LEFT JOIN hosted_customers hc ON hc.customer_id=c.customer_id JOIN specialists sp ON sp.id=e.specialist_id AND sp.context_id=c.id JOIN specialist_config_versions v ON v.id=e.config_version_id AND v.specialist_id=sp.id WHERE e.binding_id=$1 AND e.actor_id=$2 AND a.id=$3 AND c.id::text=$4 AND a.user_id=c.user_id AND a.customer_id IS NOT DISTINCT FROM c.customer_id AND c.revision=e.context_revision AND g.revision=e.grant_revision AND sp.current_version_id=e.config_version_id AND v.revision=e.config_revision AND NOT sp.archived AND NOT c.archived AND NOT g.revoked AND o.disabled_at IS NULL AND (hc.customer_id IS NULL OR hc.status='active') AND security_authority_current(g.security_generation) FOR SHARE OF e,c,g,o,sp,v")
        .bind(s.binding_id).bind(s.actor_id).bind(s.tenant_id).bind(&s.upstream_project_id).fetch_optional(&mut **tx).await?.ok_or(Error::Denied)?;
    let owner = row.try_get("user_id")?;
    let customer = row.try_get("customer_id")?;
    let operator: Uuid = row.try_get("operator_id")?;
    let mut caps: Vec<Capability> = serde_json::from_value(row.try_get("context_capabilities")?)?;
    let frozen: Vec<Capability> = serde_json::from_value(row.try_get("capabilities")?)?;
    caps.retain(|c| frozen.contains(c));
    let mut next: Option<Uuid> = row.try_get("parent_id")?;
    let mut seen = vec![row.try_get::<Uuid, _>("id")?];
    while let Some(id) = next {
        if seen.len() >= 32 || seen.contains(&id) {
            return Err(Error::Denied);
        }
        seen.push(id);
        let r = sqlx::query("SELECT c.parent_id,g.capabilities FROM specialist_contexts c JOIN specialist_context_grants g ON g.context_id=c.id AND g.operator_id=c.operator_id WHERE c.id=$1 AND c.user_id=$2 AND c.customer_id IS NOT DISTINCT FROM $3 AND c.operator_id=$4 AND NOT c.archived AND NOT g.revoked AND security_authority_current(g.security_generation) FOR SHARE OF c,g")
            .bind(id).bind(owner).bind(customer).bind(operator).fetch_optional(&mut **tx).await?.ok_or(Error::Denied)?;
        let current: Vec<Capability> = serde_json::from_value(r.try_get("capabilities")?)?;
        caps.retain(|c| current.contains(c));
        next = r.try_get("parent_id")?;
    }
    let capture = matches!(
        capability,
        "remember" | "correct" | "forget" | "memory.judge" | "memory.execute_promotion"
    );
    if (capability == "recall" && !caps.contains(&Capability::MemoryRead))
        || (capture && write && !caps.contains(&Capability::MemoryCapture))
    {
        return Err(Error::Denied);
    }
    let mode: Mode = serde_json::from_value(Value::String(row.try_get("mode")?))?;
    if capability == "recall" && mode == Mode::Off {
        return Err(Error::Denied);
    }
    Ok(Authority {
        owner,
        operator,
        customer,
        context_revision: row.try_get("revision")?,
        grant_revision: row.try_get("grant_revision")?,
        mode,
        capture_allowed: caps.contains(&Capability::MemoryCapture),
        runtime: serde_json::from_value(row.try_get("runtime")?)?,
    })
}

impl Access {
    pub(in crate::memory) async fn business_source(
        &mut self,
        source: &BusinessApplicability,
    ) -> Result<()> {
        source.validate().map_err(|_| Error::Invalid)?;
        let authority = self.business.as_ref().ok_or(Error::Denied)?;
        if source.owner_id != authority.owner
            || source.customer_id != authority.customer
            || source.context_id.0.to_string() != self.scope.upstream_project_id
            || source.context_revision != authority.context_revision
            || source.grant_revision != authority.grant_revision
            || !source.revision_known()
        {
            return Err(Error::Denied);
        }
        validate_source(&mut self.tx, &self.scope, source).await
    }
    pub(in crate::memory) fn effective_mode(&self) -> Mode {
        self.business.as_ref().map_or_else(
            || self.fence.mode.clone(),
            |b| {
                intersect_modes(&[
                    self.fence.mode.clone(),
                    if !b.capture_allowed && b.mode == Mode::Learn {
                        Mode::ReadOnly
                    } else {
                        b.mode.clone()
                    },
                ])
            },
        )
    }
}
pub(in crate::memory) async fn validate_source(
    tx: &mut Transaction<'static, Postgres>,
    scope: &Scope,
    source: &BusinessApplicability,
) -> Result<()> {
    let live: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_capture_sources s JOIN memory_facade_bindings b ON b.id=s.binding_id JOIN specialist_contexts c ON c.id=b.business_context_id JOIN specialist_context_grants g ON g.context_id=c.id AND g.operator_id=c.operator_id WHERE s.binding_id=$1 AND s.source_kind='business' AND s.incarnation=$2 AND s.business_applicability=$3 AND NOT s.erased AND NOT s.excluded AND NOT s.internal AND c.user_id=$5 AND c.customer_id IS NOT DISTINCT FROM $6 AND c.revision=$7 AND g.revision=$8 AND NOT c.archived AND NOT g.revoked AND security_authority_current(g.security_generation) AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=$4 AND (f.source_incarnation=s.incarnation OR f.lineage_id=s.lineage)))")
        .bind(scope.binding_id).bind(source.source_incarnation_id).bind(serde_json::to_value(source)?)
        .bind(scope.tenant_id).bind(source.owner_id).bind(source.customer_id).bind(source.context_revision).bind(source.grant_revision)
        .fetch_one(&mut **tx).await?;
    if !live {
        return Err(Error::NotFound);
    }
    Ok(())
}
