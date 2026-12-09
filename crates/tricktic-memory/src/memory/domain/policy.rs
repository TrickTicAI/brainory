use super::*;

/// Applicability selects within permission; callers must first authorize scope.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    #[serde(default)]
    pub business_context_id: Option<Uuid>,
    pub workspace_id: Option<Uuid>,
    pub observation_id: Option<Uuid>,
    #[serde(default)]
    pub include_historical_workspaces: bool,
}

pub fn applicable(record: &Record, selection: &Selection) -> bool {
    match &record.applicability {
        Applicability::OwnerPreference | Applicability::Project { .. } => true,
        Applicability::BusinessContext { scope } => {
            selection.business_context_id == Some(scope.context_id.0)
        }
        Applicability::Quarantine => false,
        Applicability::Workspace { observation } => {
            selection.include_historical_workspaces
                || (selection.workspace_id == Some(observation.workspace_id)
                    && selection.observation_id == Some(observation.id))
        }
    }
}
pub(in crate::memory) fn business_context(scope: &memory_protocol::memory::Scope) -> Option<Uuid> {
    if scope.scope_type == "business_context" && scope.repository_id.is_none() {
        scope.upstream_project_id.parse().ok()
    } else {
        None
    }
}

pub fn recallable(record: &Record, selection: &Selection, at: time::OffsetDateTime) -> bool {
    record.status == "active"
        && record.deleted_at.is_none()
        && record.trust_tier != "derived_untrusted"
        && (record.instruction_risk != "high" || record.verified_at.is_some())
        && record.review_status == "approved"
        && timestamp(&record.valid_from).is_ok_and(|t| t <= at)
        && record
            .valid_until
            .as_ref()
            .is_none_or(|s| timestamp(s).is_ok_and(|t| at < t))
        && record
            .expires_at
            .as_ref()
            .is_none_or(|s| timestamp(s).is_ok_and(|t| at < t))
        && applicable(record, selection)
}

/// All applicability changes require exact reviewed preview, including demotion.
/// No display branch rename/rebase is ever a promotion decision.
pub fn applicability_changed(before: &Record, after: &Record) -> bool {
    before.applicability != after.applicability
}

/// Owner curation cannot use generic edits to rewrite typed operational identity.
pub fn validate_edit(before: &Record, after: &Record) -> Result<(), Invalid> {
    after.validate()?;
    if before.lineage_parents != after.lineage_parents {
        return Err(Invalid("lineage_parents"));
    }
    if before.lineage_id != after.lineage_id
        || after.predecessor_id.as_deref() != Some(&before.id)
        || after.revision != before.revision + 1
        || before.id == after.id
    {
        return Err(Invalid("lineage"));
    }
    if before.deleted_at.is_some() || before.status == "deleted" {
        return Err(Invalid("deleted"));
    }
    if matches!(before.kind.as_str(), "pointer" | "procedural") {
        return Err(Invalid("typed_operational_edit_required"));
    }
    if before.kind != after.kind {
        return Err(Invalid("kind"));
    }
    if after.status == "superseded" {
        return Err(Invalid("status"));
    }
    Ok(())
}
