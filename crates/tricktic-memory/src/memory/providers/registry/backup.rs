//! One opt-in backup per background surface. Selection never dispatches a call.
use super::*;
use sqlx::{Postgres, Transaction};
impl Providers {
    pub(super) async fn background_selection(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        scope: &Scope,
        surface: Surface,
        primary: &Model,
    ) -> Result<(Model, Value)> {
        let configured: Option<(i64, Value)> = sqlx::query_as("SELECT revision,backup_model FROM memory_generation_backups WHERE tenant_id=$1 AND surface=$2 AND enabled AND primary_model=$3 FOR SHARE")
            .bind(scope.tenant_id).bind(surface.key()).bind(json!(primary)).fetch_optional(&mut **tx).await?;
        let Some((revision, backup)) = configured else {
            return Ok((primary.clone(), Value::Null));
        };
        let adapter = self
            .adapters
            .get(&primary.provider)
            .ok_or(Error::Unavailable)?;
        let account = adapter.credential(primary).unwrap_or(&primary.provider);
        let pause: Option<String> = sqlx::query_scalar("SELECT coalesce(p.reason,'quota') FROM memory_background_accounts p LEFT JOIN memory_provider_account_credentials c ON c.tenant_id=p.tenant_id AND c.provider=p.provider WHERE p.tenant_id=$1 AND p.provider=$2 AND p.credential_revision=coalesce(c.revision,0) AND (p.paused_until>clock_timestamp() OR p.probe_until>clock_timestamp())")
            .bind(scope.tenant_id).bind(account).fetch_optional(&mut **tx).await?;
        if let Some(reason) = pause {
            Ok((
                serde_json::from_value(backup)?,
                json!({"position":1,"reason":reason,"configuration_revision":revision,"primary":super::super::generation::identity(primary)}),
            ))
        } else {
            Ok((
                primary.clone(),
                json!({"position":0,"configuration_revision":revision}),
            ))
        }
    }
    /// Revalidate the admitted model without reselecting on a changing circuit.
    pub(in crate::memory::providers) async fn generation_selection_current(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        scope: &Scope,
        surface: Surface,
        assignment: &Assignment,
        model: &Model,
    ) -> Result<()> {
        let Assignment::Model { selection: primary } = assignment else {
            return Err(Error::Cancelled);
        };
        if **primary != *model {
            let backup: Option<Value> = sqlx::query_scalar("SELECT backup_model FROM memory_generation_backups WHERE tenant_id=$1 AND surface=$2 AND enabled AND primary_model=$3 FOR SHARE")
                .bind(scope.tenant_id).bind(surface.key()).bind(json!(primary)).fetch_optional(&mut **tx).await?;
            if backup != Some(json!(model)) {
                return Err(Error::Cancelled);
            }
        }
        self.validate_assignment(
            surface,
            &Assignment::Model {
                selection: Box::new(model.clone()),
            },
        )
    }
}
