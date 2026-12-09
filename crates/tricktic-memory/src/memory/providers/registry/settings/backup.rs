//! Explicit owner activation of a tested backup. Does not change primary roles.
use super::*;
use memory_protocol::memory::providers::generation::SetBackup;
fn supported(role: Role) -> Result<()> {
    if matches!(role, Role::Writer | Role::Judge) {
        Ok(())
    } else {
        Err(Error::Invalid)
    }
}
impl Providers {
    pub(super) async fn backup_view(&self, a: &mut Access, role: Role) -> Result<Value> {
        supported(role)?;
        let surfaces: Vec<&str> = role.surfaces().iter().map(|s| s.key()).collect();
        let rows: Vec<(String,i64,bool,Value,Value)> = sqlx::query_as("SELECT surface,revision,enabled,primary_model,backup_model FROM memory_generation_backups WHERE tenant_id=$1 AND surface=ANY($2) ORDER BY surface")
            .bind(a.scope.tenant_id).bind(&surfaces).fetch_all(&mut *a.tx).await?;
        let mut configurations = Vec::new();
        for (surface, revision, enabled, primary, backup) in &rows {
            let current: Option<Value> = sqlx::query_scalar("SELECT active->'selection' FROM memory_provider_assignments WHERE binding_id=$1 AND surface=$2")
                .bind(a.scope.binding_id).bind(surface).fetch_optional(&mut *a.tx).await?.flatten();
            let applies = current.as_ref() == Some(primary);
            let reason = if !enabled {
                "disabled"
            } else if applies {
                "exact_primary_match"
            } else if current.is_none() {
                "primary_unconfigured"
            } else if current.as_ref().map(|v| &v["credential"]) != Some(&primary["credential"]) {
                "primary_credential_changed"
            } else {
                "primary_configuration_changed"
            };
            let primary_paused: bool = sqlx::query_scalar("SELECT memory_generation_paused($1,$2)")
                .bind(a.scope.tenant_id)
                .bind(primary)
                .fetch_one(&mut *a.tx)
                .await?;
            let backup_paused: bool = sqlx::query_scalar("SELECT memory_generation_paused($1,$2)")
                .bind(a.scope.tenant_id)
                .bind(backup)
                .fetch_one(&mut *a.tx)
                .await?;
            let state = if !enabled {
                "disabled"
            } else if !applies {
                "primary_changed"
            } else if primary_paused && backup_paused {
                "waiting"
            } else if primary_paused {
                "backup"
            } else {
                "primary"
            };
            configurations.push(json!({"surface":surface,"revision":revision,"enabled":enabled,"applicable":*enabled && applies,"reason":reason,"state":state,
                "primary":self.model_ref(&serde_json::from_value(primary.clone())?),"backup":self.model_ref(&serde_json::from_value(backup.clone())?)}));
        }
        let attempts: Vec<Value> = sqlx::query_scalar("SELECT jsonb_build_object('id',id,'provider',assignment->>'provider','model',assignment->>'model','state',state,'routing',routing,'failure',failure,'at',created_at) FROM memory_provider_usage WHERE tenant_id=$1 AND surface=ANY($2) AND purpose='learning' ORDER BY created_at DESC LIMIT 12")
            .bind(a.scope.tenant_id).bind(&surfaces).fetch_all(&mut *a.tx).await?;
        Ok(
            json!({"contract":"memory.background-fallback.v1","revision":rows.iter().map(|r|r.1).sum::<i64>(),"configurations":configurations,"attempts":attempts}),
        )
    }
    pub(super) async fn set_backup(
        &self,
        a: &mut Access,
        role: Role,
        expected: i64,
        body: SetBackup,
    ) -> Result<Value> {
        supported(role)?;
        // Serialize backup changes even before their first rows exist.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,101101))")
            .bind(a.scope.tenant_id.to_string())
            .execute(&mut *a.tx)
            .await?;
        let view = self.backup_view(a, role).await?;
        if view["revision"] != expected {
            return Err(Error::Conflict);
        }
        let surfaces: Vec<&str> = role.surfaces().iter().map(|s| s.key()).collect();
        if !body.enabled {
            sqlx::query("UPDATE memory_generation_backups SET enabled=false,revision=revision+1,updated_at=clock_timestamp() WHERE tenant_id=$1 AND surface=ANY($2)")
                .bind(a.scope.tenant_id).bind(&surfaces).execute(&mut *a.tx).await?;
        } else {
            let choice = body.choice.as_deref().ok_or(Error::Invalid)?;
            let rows = self.role_rows(a, role, false).await?;
            for row in &rows {
                let Some(Assignment::Model { selection: backup }) = &row.draft else {
                    return Err(Error::TestRequired);
                };
                if row.health != "ready" || !row.fresh || choice_id(backup) != choice {
                    return Err(Error::TestRequired);
                }
                let verified: Option<Value> = sqlx::query_scalar("SELECT verified_context FROM memory_provider_assignments WHERE binding_id=$1 AND surface=$2 AND revision=$3 FOR SHARE")
                    .bind(a.scope.binding_id).bind(row.surface.key()).bind(row.revision).fetch_optional(&mut *a.tx).await?.flatten();
                if verified.as_ref() != Some(&self.verification_context(a, row.surface).await?) {
                    return Err(Error::TestRequired);
                }
                self.validate_assignment(row.surface, row.draft.as_ref().unwrap())?;
                self.independent_default(a, row.surface, row.draft.as_ref().unwrap())
                    .await?;
                let primary: Value = sqlx::query_scalar("SELECT active FROM memory_provider_assignments WHERE binding_id=$1 AND surface=$2 FOR SHARE")
                    .bind(a.scope.binding_id).bind(row.surface.key()).fetch_one(&mut *a.tx).await?;
                let Assignment::Model { selection: primary } = serde_json::from_value(primary)?
                else {
                    return Err(Error::Invalid);
                };
                // A backup must use a different account; two models on one paused
                // subscription cannot provide availability.
                let account = |m: &Model| {
                    self.adapters
                        .get(&m.provider)
                        .and_then(|p| p.credential(m))
                        .unwrap_or("")
                        .to_owned()
                };
                if primary.provider == backup.provider
                    || (!account(&primary).is_empty() && account(&primary) == account(backup))
                {
                    return Err(Error::Invalid);
                }
                let bindings: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM memory_facade_bindings WHERE account_id=$1 AND revoked_at IS NULL")
                    .bind(a.scope.tenant_id).fetch_all(&mut *a.tx).await?;
                for binding in bindings {
                    self.independent_assignment(&mut a.tx, binding, row.surface, backup)
                        .await?;
                }
                if !self
                    .account_live(&mut a.tx, a.scope.tenant_id, backup)
                    .await?
                {
                    return Err(Error::NotFound);
                }
                sqlx::query("INSERT INTO memory_generation_backups(tenant_id,surface,enabled,primary_model,backup_model) VALUES($1,$2,true,$3,$4) ON CONFLICT(tenant_id,surface) DO UPDATE SET enabled=true,primary_model=excluded.primary_model,backup_model=excluded.backup_model,revision=memory_generation_backups.revision+1,updated_at=clock_timestamp()")
                    .bind(a.scope.tenant_id).bind(row.surface.key()).bind(json!(primary)).bind(json!(backup)).execute(&mut *a.tx).await?;
            }
        }
        record(
            a,
            "model",
            role.key(),
            "fallback",
            json!({"enabled":body.enabled,"choice":body.choice}),
        )
        .await?;
        self.backup_view(a, role).await
    }
}
