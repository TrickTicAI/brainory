use super::*;
impl Access {
    pub(in crate::memory) fn learning(&self) -> Result<()> {
        if self.effective_mode() != Mode::Learn || self.fence.paused || self.scope.read_only {
            Err(Error::Denied)
        } else {
            Ok(())
        }
    }
    pub(in crate::memory) async fn admit(&mut self, p: &mut Proposal) -> Result<()> {
        self.authorize_record(&p.record)?;
        if self.scope.actor_kind == ActorKind::Owner
            && (self.scope.scope_type != "business_context" || p.admission_id.is_none())
        {
            self.verify_observation(&p.record).await?;
            for s in &mut p.sources {
                s.id = format!("memsrc_{}", Uuid::new_v4());
                let document = super::policy::document_source(s);
                s.trust_tier = if document {
                    "derived_untrusted"
                } else {
                    "owner"
                }
                .into();
                s.source_authority = if document { "external" } else { "owner" }.into();
            }
            return Ok(());
        }
        self.learning()?;
        let id = p.admission_id.ok_or(Error::Denied)?;
        let credential = self.credential().await?;
        let row=sqlx::query("SELECT observation,sources,expires_at FROM memory_write_admissions WHERE id=$1 AND binding_id=$2 AND actor_id=$3 AND credential_id=$4 AND fence=$5 AND NOT excluded AND revoked_at IS NULL AND expires_at>clock_timestamp() FOR SHARE")
            .bind(id).bind(self.scope.binding_id).bind(self.scope.actor_id).bind(credential).bind(serde_json::to_value(&self.fence)?).fetch_optional(&mut *self.tx).await?.ok_or(Error::Denied)?;
        self.constrain_deadline(row.try_get("expires_at")?);
        let admitted = crate::memory::capture::applicability(row.try_get("observation")?)?;
        if p.record.applicability != admitted {
            return Err(Error::Denied);
        }
        if let Applicability::BusinessContext { scope } = &admitted {
            self.business_source(scope).await?;
        }
        // Sources come from an authenticated admission. Agent source labels are
        // retained only in the input receipt MAC, never used as authority.
        p.sources = serde_json::from_value(row.try_get("sources")?)?;
        for s in &mut p.sources {
            s.id = format!("memsrc_{}", Uuid::new_v4());
            s.trust_tier = "derived_untrusted".into();
            s.source_authority = "agent".into();
        }
        if let Some(t) = &p.target {
            let v = self.current_target(t).await?;
            if v.record.applicability != p.record.applicability {
                return Err(Error::Denied);
            }
        }
        Ok(())
    }
    /// EX-08: an authenticated host's agent grant writes to its project or
    /// global binding without a workspace admission. The binding fixes the
    /// applicability; the only source is the server's host attestation.
    pub(in crate::memory) async fn admit_host(
        &mut self,
        p: &mut Proposal,
        host: Source,
    ) -> Result<()> {
        self.learning()?;
        let expected = host_applicability(&self.scope)?;
        if self.scope.actor_kind != ActorKind::Agent || p.record.applicability != expected {
            return Err(Error::Denied);
        }
        self.authorize_record(&p.record)?;
        if let Some(t) = &p.target {
            let v = self.current_target(t).await?;
            if v.record.applicability != expected {
                return Err(Error::Denied);
            }
        }
        p.sources = vec![Source {
            id: format!("memsrc_{}", Uuid::new_v4()),
            trust_tier: "derived_untrusted".into(),
            source_authority: "agent".into(),
            ..host
        }];
        Ok(())
    }
    pub(in crate::memory) async fn candidate_admission(&mut self, c: &Candidate) -> Result<()> {
        self.candidate_source_admission(c).await?;
        if let Some(t) = &c.proposal.target {
            self.current_target(t).await?;
        }
        Ok(())
    }
    pub(in crate::memory) async fn candidate_source_admission(
        &mut self,
        c: &Candidate,
    ) -> Result<()> {
        let sources: Vec<_> = c
            .proposal
            .sources
            .iter()
            .map(|s| s.incarnation_id)
            .collect();
        let mut lineages = c.proposal.record.lineage_parents.clone();
        lineages.push(c.proposal.record.lineage_id);
        self.check_write_fences(&lineages, &sources).await?;
        if self.scope.actor_kind != ActorKind::Owner {
            self.learning()?;
        }
        if let Some(id) = c.proposal.admission_id {
            let expiry:Option<OffsetDateTime>=sqlx::query_scalar("SELECT expires_at FROM memory_write_admissions WHERE id=$1 AND binding_id=$2 AND fence=$3 AND NOT excluded AND revoked_at IS NULL AND expires_at>clock_timestamp() FOR SHARE")
                .bind(id).bind(self.scope.binding_id).bind(serde_json::to_value(&self.fence)?).fetch_optional(&mut *self.tx).await?;
            self.constrain_deadline(expiry.ok_or(Error::Conflict)?);
        }
        Ok(())
    }
}

/// The one applicability a host write can have: the whole project, or the
/// owner's global preferences. Other bindings take no host writes.
pub(super) fn host_applicability(scope: &Scope) -> Result<Applicability> {
    match (scope.repository_id, scope.scope_type.as_str()) {
        (Some(repository_id), "project") => Ok(Applicability::Project { repository_id }),
        (None, "global_user") => Ok(Applicability::OwnerPreference),
        _ => Err(Error::Denied),
    }
}
