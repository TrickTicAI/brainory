use super::*;
use crate::memory::domain::{self, Record};
impl Worker {
    pub(super) async fn gate(&self, s: &Submission) -> Result<Access> {
        self.gate_access(s, false).await
    }
    /// Only the DB-only leaf commit needs exclusive content admission.
    pub(super) async fn commit_gate(&self, s: &Submission) -> Result<Access> {
        self.gate_access(s, true).await
    }
    async fn gate_access(&self, s: &Submission, content_write: bool) -> Result<Access> {
        if s.version != VERSION {
            return Err(Error::Invalid);
        }
        let (d, _) = self.registry.get(&s.kind)?;
        let r = &s.reference;
        if !d.purpose.matches(&r.purpose) {
            return Err(Error::Denied);
        }
        let mut a = self
            .store
            .job_access(
                &r.scope,
                &r.fence,
                d.capability,
                r.purpose != Purpose::Replay,
                content_write,
            )
            .await?;
        if (r.purpose == Purpose::Learning && a.effective_mode() != Mode::Learn)
            || (r.purpose == Purpose::Replay && a.effective_mode() == Mode::Off)
        {
            return Err(Error::Denied);
        }
        if s.kind == "memory.usefulness_judge"
            && !crate::memory::feedback::admit_automatic_grading(&mut a.tx).await?
        {
            return Err(Error::Denied);
        }
        match r.purpose {
            Purpose::Learning if r.fence.mode != Mode::Learn || r.fence.paused => {
                return Err(Error::Denied)
            }
            Purpose::Replay if r.fence.mode == Mode::Off => return Err(Error::Denied),
            Purpose::Management | Purpose::Setup
                if r.scope.actor_kind != memory_protocol::memory::ActorKind::Owner =>
            {
                return Err(Error::Denied)
            }
            _ => {}
        }
        if r.sources.is_empty() && (r.purpose != Purpose::Setup || !s.payload.is_null()) {
            return Err(Error::Invalid);
        }
        let selection = domain::policy::Selection {
            business_context_id: crate::memory::domain::policy::business_context(&r.scope),
            workspace_id: r.workspace_id,
            observation_id: r.observation_id,
            include_historical_workspaces: false,
        };
        for source in &r.sources {
            let erased:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1 AND (lineage_id=$2 OR source_incarnation=$3))")
                .bind(r.scope.tenant_id).bind(source.lineage).bind(source.incarnation).fetch_one(&mut *a.tx).await?;
            if erased {
                return Err(Error::Denied);
            }
            if source.family != "items" {
                let port = self
                    .registry
                    .sources
                    .get(&source.family)
                    .ok_or(Error::Unavailable)?;
                port.validate(&mut a.tx, r, source).await?;
                continue;
            }
            let row = a.stored(&source.id).await?;
            if row.recorded_until.is_some() {
                return Err(Error::Denied);
            }
            let record: Record = serde_json::from_value(row.payload)?;
            a.authorize_record(&record)?;
            if let domain::Applicability::BusinessContext { scope } = &record.applicability {
                a.business_source(scope).await?;
            }
            if record.revision != source.revision
                || record.lineage_id != source.lineage
                || !domain::policy::applicable(&record, &selection)
                || record.status != "active"
                || record.deleted_at.is_some()
            {
                return Err(Error::Denied);
            }
            let live:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_sources WHERE tenant_id=$1 AND item_id=$2 AND incarnation_id=$3 AND payload IS NOT NULL AND coalesce(payload->>'revoked','false')<>'true' AND coalesce(payload->'metadata'->>'revoked','false')<>'true' AND payload->>'deleted_at' IS NULL)")
                .bind(r.scope.tenant_id).bind(&source.id).bind(source.incarnation).fetch_one(&mut *a.tx).await?;
            if !live {
                return Err(Error::Denied);
            }
        }
        Ok(a)
    }
    pub(super) async fn lease(&self, a: &mut Access, c: &Claim) -> Result<()> {
        let until:Option<OffsetDateTime>=sqlx::query_scalar("SELECT least(j.lease_until,g.expires_at) FROM memory_jobs j JOIN memory_facade_grants g ON g.binding_id=j.binding_id AND g.actor_id=j.actor_id WHERE j.id=$1 AND j.lease=$2 AND j.state='running' AND j.lease_until>clock_timestamp() AND g.expires_at>clock_timestamp() AND g.revoked_at IS NULL AND security_authority_current(g.security_generation) FOR UPDATE OF j FOR SHARE OF g")
            .bind(c.id).bind(c.token).fetch_optional(&mut *a.tx).await?.flatten();
        a.constrain_deadline(until.ok_or(Error::Lease)?);
        Ok(())
    }
}
