//! Writer/Judge separation is checked at apply and again under call admission.
use super::*;
use sqlx::{Postgres, Transaction};

fn opposite(s: Surface) -> &'static [Surface] {
    match s {
        Surface::Distill => &[
            Surface::DistillQualityJudge,
            Surface::UsefulnessJudge,
            Surface::PromotionAuditJudge,
        ],
        Surface::DistillQualityJudge | Surface::UsefulnessJudge | Surface::PromotionAuditJudge => {
            &[Surface::Distill]
        }
        _ => &[],
    }
}
fn check(model: &Model, assignment: &Value) -> Result<Option<Model>> {
    let Assignment::Model { selection } = serde_json::from_value(assignment.clone())? else {
        return Ok(None);
    };
    if super::super::generation::same_model(&model.model, &selection.model) {
        return Err(Error::JudgeIsWriter);
    }
    Ok(Some(*selection))
}
impl Providers {
    /// Returns the applied Writer snapshot for judgment provenance. No model
    /// is inferred when Writer is off. Revisions do not make a model independent.
    pub(in crate::memory::providers) async fn independent_assignment(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        binding: Uuid,
        surface: Surface,
        model: &Model,
    ) -> Result<Value> {
        let mut writer = Value::Null;
        for other in opposite(surface) {
            let value: Option<Value> = sqlx::query_scalar("SELECT active FROM memory_provider_assignments WHERE binding_id=$1 AND surface=$2 FOR SHARE")
                .bind(binding).bind(other.key()).fetch_optional(&mut **tx).await?;
            let backup: Option<Value> = sqlx::query_scalar("SELECT f.backup_model FROM memory_generation_backups f JOIN memory_facade_bindings b ON b.account_id=f.tenant_id JOIN memory_provider_assignments m ON m.binding_id=b.id AND m.surface=f.surface WHERE b.id=$1 AND f.surface=$2 AND f.enabled AND f.primary_model=m.active->'selection' FOR SHARE OF f")
                .bind(binding).bind(other.key()).fetch_optional(&mut **tx).await?;
            if let Some(backup) = backup {
                check(model, &json!({"state":"model","selection":backup}))?;
            }
            if let Some(value) = value {
                if let Some(m) = check(model, &value)? {
                    if *other == Surface::Distill {
                        writer = super::super::generation::identity(&m);
                    }
                }
            }
        }
        Ok(writer)
    }
    pub(super) async fn independent_default(
        &self,
        a: &mut Access,
        surface: Surface,
        assignment: &Assignment,
    ) -> Result<()> {
        let Assignment::Model { selection } = assignment else {
            return Ok(());
        };
        // Serialize defaults across projects, including initially missing rows.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,41041))")
            .bind(a.scope.tenant_id.to_string())
            .execute(&mut *a.tx)
            .await?;
        for other in opposite(surface) {
            let value: Option<Value> = sqlx::query_scalar("SELECT assignment FROM memory_account_model_defaults WHERE account_id=$1 AND surface=$2")
                .bind(a.scope.tenant_id).bind(other.key()).fetch_optional(&mut *a.tx).await?;
            if let Some(value) = value {
                check(selection, &value)?;
            }
            // A project can retain a local override until this default changes.
            // Do not apply an account choice that would conflict in that project.
            let active: Vec<Value> = sqlx::query_scalar("SELECT m.active FROM memory_provider_assignments m JOIN memory_facade_bindings b ON b.id=m.binding_id WHERE b.account_id=$1 AND b.revoked_at IS NULL AND m.surface=$2")
                .bind(a.scope.tenant_id).bind(other.key()).fetch_all(&mut *a.tx).await?;
            for value in active {
                check(selection, &value)?;
            }
        }
        Ok(())
    }
}
