//! Same tenant serialization and cloud policy as the other provider surfaces.
use super::*;
use memory_protocol::memory::providers::Policy;
use sqlx::{Postgres, Transaction};
pub(super) async fn policies(
    tx: &mut Transaction<'static, Postgres>,
    scope: &Scope,
    settings: &Settings,
) -> Result<Vec<Policy>> {
    let mut policies = Vec::new();
    for id in [scope.tenant_id, scope.binding_id] {
        let value:serde_json::Value=sqlx::query_scalar("SELECT policy FROM memory_provider_policies WHERE tenant_id=$1 AND scope_id=$2 FOR SHARE")
            .bind(scope.tenant_id).bind(id).fetch_optional(&mut **tx).await?.ok_or(Error::Denied)?;
        let p: Policy = serde_json::from_value(value)?;
        if !p.cloud_allowed
            || p.diagnostic_body_capture
            || !p.endpoints.iter().any(|e| e == wire::ENDPOINT)
            || !p.regions.iter().any(|r| r == "provider-global")
            || p.limits.requests_per_hour == 0
            || p.limits.concurrency == 0
            || settings.config.deadline_ms > u64::from(p.limits.timeout_ms)
            || scope
                .sensitivities
                .iter()
                .any(|s| !p.sensitivities.contains(s))
        {
            return Err(Error::Denied);
        }
        policies.push(p);
    }
    Ok(policies)
}
pub(in crate::memory::providers) async fn counts(
    tx: &mut Transaction<'static, Postgres>,
    tenant: Uuid,
    binding: Option<Uuid>,
) -> Result<(i64, i64)> {
    Ok(sqlx::query_as("SELECT count(*) FILTER(WHERE created_at>=date_trunc('hour',clock_timestamp())),count(*) FILTER(WHERE state='dispatched' AND expires_at>clock_timestamp()) FROM memory_jev_usage WHERE tenant_id=$1 AND ($2::uuid IS NULL OR binding_id=$2) AND (created_at>=date_trunc('hour',clock_timestamp()) OR expires_at>clock_timestamp())")
        .bind(tenant).bind(binding).fetch_one(&mut **tx).await?)
}
impl Selector {
    pub(in crate::memory) async fn current(a: &mut Access, settings: &Settings) -> Result<()> {
        if Self::settings(a).await? != *settings {
            return Err(Error::Conflict);
        }
        policies(&mut a.tx, &a.scope, settings).await?;
        let c = settings.config.credential.as_ref().ok_or(Error::NotFound)?;
        let live:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_provider_account_credentials WHERE tenant_id=$1 AND provider='jev' AND id=$2 AND revision=$3 AND NOT revoked)")
            .bind(a.scope.tenant_id).bind(c.id).bind(c.revision).fetch_one(&mut *a.tx).await?;
        if !live {
            return Err(Error::NotFound);
        }
        Ok(())
    }
}
