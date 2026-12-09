use super::*;
/// New assignments name no key: calls use the account key for the model's
/// provider (EX-17). Assignments applied earlier keep their reference.
fn project_key_free(assignment: &Assignment) -> Result<()> {
    match assignment {
        Assignment::Model { selection } if selection.credential.is_some() => Err(Error::Invalid),
        _ => Ok(()),
    }
}
impl Providers {
    pub(super) async fn verification_context(
        &self,
        a: &mut Access,
        surface: Surface,
    ) -> Result<Value> {
        let mut policies = Vec::new();
        for id in [a.scope.tenant_id, a.scope.binding_id] {
            let revision:Option<i64>=sqlx::query_scalar("SELECT revision FROM memory_provider_policies WHERE tenant_id=$1 AND scope_id=$2 FOR SHARE").bind(a.scope.tenant_id).bind(id).fetch_optional(&mut *a.tx).await?;
            policies.push(revision);
        }
        let assignment:Option<Value>=sqlx::query_scalar("SELECT coalesce(draft,active) FROM memory_provider_assignments WHERE binding_id=$1 AND surface=$2")
            .bind(a.scope.binding_id).bind(surface.key()).fetch_optional(&mut *a.tx).await?;
        let contract = if let Some(Assignment::Model { selection: m }) =
            assignment.map(serde_json::from_value).transpose()?
        {
            self.adapters.get(&m.provider).map(
                |p| json!({"modes":p.generation_modes(&m),"retention":p.generation_retention(&m)}),
            )
        } else {
            None
        };
        // Qualification is for this exact primary as well as the proposed draft.
        // A changed primary must be explicitly re-tested before backup rebinding.
        let primary: Option<Value> = sqlx::query_scalar("SELECT active FROM memory_provider_assignments WHERE binding_id=$1 AND surface=$2 FOR SHARE")
            .bind(a.scope.binding_id).bind(surface.key()).fetch_optional(&mut *a.tx).await?;
        Ok(
            json!({"scope":a.scope,"fence":a.fence,"policy_revisions":policies,"generation_contract":contract,"primary":primary}),
        )
    }
    pub(in crate::memory::providers) fn validate_assignment(
        &self,
        surface: Surface,
        assignment: &Assignment,
    ) -> Result<()> {
        match assignment {
            Assignment::Unconfigured => Ok(()),
            Assignment::Deterministic
                if matches!(
                    surface,
                    Surface::Embedding | Surface::Rerank | Surface::QueryExpansion
                ) =>
            {
                Ok(())
            }
            Assignment::Model { selection: m } => {
                if m.capability != capability(surface)
                    || [
                        &m.provider,
                        &m.model,
                        &m.model_revision,
                        &m.catalog_revision,
                        &m.region,
                    ]
                    .iter()
                    .any(|s| {
                        s.is_empty() || s.len() > 200 || !s.bytes().all(|b| b.is_ascii_graphic())
                    })
                    || m.space
                        .as_ref()
                        .is_some_and(|s| s.is_empty() || s.len() > 200)
                    || (surface == Surface::Embedding && m.space.is_none())
                {
                    return Err(Error::Invalid);
                }
                adapters::endpoint(&m.endpoint, m.placement)?;
                if self.shipped_search
                    && matches!(surface, Surface::Embedding | Surface::Rerank)
                    && crate::memory::retrieval::models::calibrated(surface, m).is_none()
                {
                    return Err(Error::Unavailable);
                }
                if serde_json::to_vec(&m.parameters)?.len() > 8192 {
                    return Err(Error::Invalid);
                }
                // Missing adapter/catalog is explicit unavailable; no custom
                // model silently inherits another model's capability or price.
                let adapter = self.adapters.get(&m.provider).ok_or(Error::Unavailable)?;
                if !adapter.offers(m) {
                    return Err(Error::Unavailable);
                }
                Ok(())
            }
            _ => Err(Error::Invalid),
        }
    }
    pub(super) async fn surfaces(&self, a: &mut Access) -> Result<Value> {
        let mut result = Vec::new();
        let mut policies = Vec::new();
        for id in [a.scope.tenant_id, a.scope.binding_id] {
            let p: Option<Value> = sqlx::query_scalar(
                "SELECT policy FROM memory_provider_policies WHERE tenant_id=$1 AND scope_id=$2",
            )
            .bind(a.scope.tenant_id)
            .bind(id)
            .fetch_optional(&mut *a.tx)
            .await?;
            if let Some(p) = p {
                policies.push(serde_json::from_value::<Policy>(p)?);
            }
        }
        let grade: bool =
            sqlx::query_scalar("SELECT enabled FROM memory_usefulness_grading WHERE singleton")
                .fetch_one(&mut *a.tx)
                .await?;
        for s in Surface::ALL {
            let row = sqlx::query(
                "SELECT * FROM memory_provider_assignments WHERE binding_id=$1 AND surface=$2",
            )
            .bind(a.scope.binding_id)
            .bind(s.key())
            .fetch_optional(&mut *a.tx)
            .await?;
            let (
                revision,
                active_revision,
                active,
                draft,
                health,
                checked_at,
                draft_state,
                draft_checked_at,
            ) = if let Some(r) = row {
                (
                    r.try_get("revision")?,
                    r.try_get("active_revision")?,
                    serde_json::from_value(r.try_get("active")?)?,
                    r.try_get::<Option<Value>, _>("draft")?
                        .map(serde_json::from_value)
                        .transpose()?,
                    r.try_get::<String, _>("active_health")?,
                    r.try_get::<Option<time::OffsetDateTime>, _>("active_checked_at")?
                        .map(|t| t.to_string()),
                    Some(r.try_get::<String, _>("health")?),
                    r.try_get::<Option<time::OffsetDateTime>, _>("checked_at")?
                        .map(|t| t.to_string()),
                )
            } else {
                (
                    0,
                    0,
                    default_assignment(s),
                    None,
                    "unverified".into(),
                    None,
                    None,
                    None,
                )
            };
            let required = a.fence.mode != memory_protocol::memory::Mode::Off
                && (grade || s != Surface::UsefulnessJudge)
                && s != Surface::LearnedRerank
                && (a.fence.mode == memory_protocol::memory::Mode::Learn
                    || matches!(
                        s,
                        Surface::Embedding | Surface::Rerank | Surface::QueryExpansion
                    ));
            let (state, message, action) = match &active {
                Assignment::Unconfigured => (
                    "unconfigured",
                    "No model is configured for this memory feature.",
                    "Choose a model when you want to enable this feature.",
                ),
                Assignment::Deterministic => (
                    "deterministic",
                    "This feature uses deterministic local processing without a paid model.",
                    "No model setup is required.",
                ),
                Assignment::Model { selection: m } => {
                    if !self.account_live(&mut a.tx, a.scope.tenant_id, m).await? {
                        (
                            "credentials",
                            "This account has no current key for the model's provider.",
                            "Replace the account key for this provider; every project then uses it.",
                        )
                    } else if self.validate_assignment(s, &active).is_err() {
                        (
                            "unavailable",
                            "The assigned model revision is unavailable.",
                            "Refresh its catalog and review a new draft.",
                        )
                    } else if policies.len() != 2
                        || policies.iter().any(|p| !policy::allows(p, m, &[]))
                    {
                        (
                            "policy_denied",
                            "Current tenant or project policy blocks this provider.",
                            "Review cloud, endpoint, region and content permissions.",
                        )
                    } else if s == Surface::LearnedRerank
                        && self
                            .learned_live(&mut a.tx, a.scope.binding_id, m)
                            .await
                            .is_err()
                    {
                        (
                            "optional_standby",
                            "The optional trained model has no current approved serving artifact.",
                            "Keep the incumbent, or review training lineage and A/B evidence before promotion.",
                        )
                    } else if health == "ready" {
                        (
                            "ready",
                            "The selected model passed its bounded connection test.",
                            "Review usage limits before running memory work.",
                        )
                    } else {
                        (
                            "unverified",
                            "This model needs a current connection test.",
                            "Test the assignment; active settings are preserved on failure.",
                        )
                    }
                }
            };
            result.push(Readiness {
                surface: s,
                title: s.title().into(),
                revision,
                active_revision,
                active,
                draft,
                required,
                state: state.into(),
                message: message.into(),
                next_action: action.into(),
                checked_at,
                draft_state,
                draft_checked_at,
            });
        }
        let modes = self.generation_readiness(&result, &a.fence, &policies, grade);
        Ok(
            json!({"surfaces":result,"generation_modes":modes,"diagnostic_body_capture":false,"mode":a.fence.mode}),
        )
    }
    pub(super) async fn save_draft(
        &self,
        a: &mut Access,
        s: Surface,
        expected: i64,
        draft: Assignment,
    ) -> Result<Value> {
        self.validate_assignment(s, &draft)?;
        project_key_free(&draft)?;
        sqlx::query("INSERT INTO memory_provider_assignments(binding_id,surface,active) VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
            .bind(a.scope.binding_id).bind(s.key()).bind(serde_json::to_value(default_assignment(s))?).execute(&mut *a.tx).await?;
        let row=sqlx::query("UPDATE memory_provider_assignments SET draft=$3,revision=revision+1,checked_at=NULL,verified_context=NULL,health='unverified' WHERE binding_id=$1 AND surface=$2 AND revision=$4 RETURNING revision")
            .bind(a.scope.binding_id).bind(s.key()).bind(serde_json::to_value(draft)?).bind(if expected==0 {1}else{expected}).fetch_optional(&mut *a.tx).await?.ok_or(Error::Conflict)?;
        Ok(
            json!({"revision":row.try_get::<i64,_>("revision")?,"state":"draft","message":"Draft saved. Test it before applying; active settings are unchanged."}),
        )
    }
    pub(super) async fn apply(&self, a: &mut Access, s: Surface, expected: i64) -> Result<Value> {
        let row=sqlx::query("SELECT draft,verified_context FROM memory_provider_assignments WHERE binding_id=$1 AND surface=$2 AND revision=$3 AND health='ready' AND checked_at>clock_timestamp()-interval '15 minutes' FOR UPDATE")
            .bind(a.scope.binding_id).bind(s.key()).bind(expected).fetch_optional(&mut *a.tx).await?.ok_or(Error::Conflict)?;
        if row
            .try_get::<Option<Value>, _>("verified_context")?
            .as_ref()
            != Some(&self.verification_context(a, s).await?)
        {
            return Err(Error::Conflict);
        }
        let value: Value = row
            .try_get::<Option<Value>, _>("draft")?
            .ok_or(Error::Conflict)?;
        let assignment: Assignment = serde_json::from_value(value)?;
        self.validate_assignment(s, &assignment)?;
        project_key_free(&assignment)?;
        if let Assignment::Model { selection } = &assignment {
            self.independent_assignment(&mut a.tx, a.scope.binding_id, s, selection)
                .await?;
        }
        let (revision,active):(i64,Value)=sqlx::query_as("UPDATE memory_provider_assignments SET active=draft,draft=NULL,revision=revision+1,active_revision=revision+1,active_health='ready',active_checked_at=checked_at WHERE binding_id=$1 AND surface=$2 RETURNING revision,active").bind(a.scope.binding_id).bind(s.key()).fetch_one(&mut *a.tx).await?;
        sqlx::query("INSERT INTO memory_provider_history(binding_id,surface,revision,active) VALUES($1,$2,$3,$4)").bind(a.scope.binding_id).bind(s.key()).bind(revision).bind(active).execute(&mut *a.tx).await?;
        Ok(
            json!({"revision":revision,"state":"active","message":"Assignment applied. No reindex or background work was started."}),
        )
    }
}
