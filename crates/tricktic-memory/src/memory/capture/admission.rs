use super::*;
impl Capture {
    /// Content-free cursor handshake; permitted even while learning is disabled.
    /// An epoch gap, unknown collector or expired heartbeat excludes all bytes
    /// since the previous boundary. No timestamp supplied by a client is trusted.
    pub async fn boundary(
        &self,
        scope: &Scope,
        fence: &Fence,
        r: BoundaryRequest,
    ) -> Result<Boundary> {
        self.boundary_inner(scope, fence, r, None).await
    }
    pub async fn business_boundary(
        &self,
        scope: &Scope,
        fence: &Fence,
        r: memory_protocol::memory::business_context::BusinessBoundaryRequest,
    ) -> Result<Boundary> {
        let source = r.source;
        self.boundary_inner(
            scope,
            fence,
            BoundaryRequest {
                version: r.version,
                source_id: r.source_id,
                observation_id: source.source_incarnation_id,
                generation: r.generation,
                end: r.end,
                uncertain: r.uncertain,
            },
            Some(source),
        )
        .await
    }
    async fn boundary_inner(
        &self,
        scope: &Scope,
        fence: &Fence,
        r: BoundaryRequest,
        business: Option<memory_protocol::memory::business_context::BusinessApplicability>,
    ) -> Result<Boundary> {
        if r.version != VERSION || r.end < 0 {
            return Err(Error::Invalid);
        }
        let mut a = self.store.access(scope, fence, "remember", false).await?;
        let row=sqlx::query("SELECT *,last_seen>clock_timestamp()-interval '60 seconds' AS fresh FROM memory_capture_sources WHERE id=$1 AND binding_id=$2 AND actor_id=$3 FOR UPDATE")
            .bind(r.source_id).bind(scope.binding_id).bind(scope.actor_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        let erased:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1 AND (lineage_id=$2 OR source_incarnation=$3))")
            .bind(scope.tenant_id).bind(row.try_get::<Uuid,_>("lineage")?).bind(row.try_get::<Uuid,_>("incarnation")?).fetch_one(&mut *a.tx).await?;
        if erased || row.try_get::<bool, _>("erased")? {
            return Err(Error::Denied);
        }
        let observation: Value = row.try_get("observation")?;
        match (applicability(observation.clone())?, business) {
            (crate::memory::domain::Applicability::Workspace { observation }, None)
                if observation.id == r.observation_id
                    && Some(observation.repository_id) == capture_repository(scope) => {}
            (
                crate::memory::domain::Applicability::BusinessContext { scope: source },
                Some(expected),
            ) if source == expected => {
                if row.try_get::<Option<Value>, _>("business_applicability")?
                    != Some(serde_json::to_value(&source)?)
                {
                    return Err(Error::Denied);
                }
                let b = a.business.as_ref().ok_or(Error::Denied)?;
                if source.owner_id != b.owner
                    || source.customer_id != b.customer
                    || source.context_revision != b.context_revision
                    || source.grant_revision != b.grant_revision
                {
                    return Err(Error::Denied);
                }
            }
            _ => return Err(Error::Denied),
        }
        let previous: i64 = row.try_get("cursor")?;
        let current = serde_json::to_value(fence)?;
        let same_generation = row.try_get::<Option<Uuid>, _>("generation")? == Some(r.generation)
            && r.end >= previous;
        let live = row.try_get::<Option<bool>, _>("fresh")?.unwrap_or(false)
            && row.try_get::<Option<Value>, _>("fence")?.as_ref() == Some(&current)
            && row.try_get::<Option<Uuid>, _>("generation")? == Some(r.generation)
            && r.end >= previous
            && !r.uncertain;
        let supported = row.try_get::<i32, _>("client_version")? == VERSION as i32;
        let eligible = supported
            && a.effective_mode() == Mode::Learn
            && !fence.paused
            && !scope.read_only
            && !row.try_get::<bool, _>("excluded")?
            && !row.try_get::<bool, _>("internal")?;
        let reason = if !supported {
            "unsupported"
        } else if !eligible {
            "excluded"
        } else if !live {
            "uncertain"
        } else {
            "admitted"
        };
        let start = if live && eligible { previous } else { r.end };
        let expires = OffsetDateTime::now_utc() + time::Duration::days(7);
        let admission = if live && eligible && r.end > start {
            Some(Uuid::new_v4())
        } else {
            None
        };
        let credential = a.credential().await?;
        if let Some(id) = admission {
            sqlx::query("INSERT INTO memory_capture_admissions(id,source_id,generation,start_offset,end_offset,fence,observation,expires_at,scope,credential_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)")
                .bind(id).bind(r.source_id).bind(r.generation).bind(start).bind(r.end).bind(&current).bind(serde_json::to_value(&observation)?).bind(expires).bind(serde_json::to_value(scope)?).bind(credential).execute(&mut *a.tx).await?;
        }
        sqlx::query("INSERT INTO memory_capture_boundaries(id,source_id,generation,start_offset,end_offset,reason,policy_epochs,admission_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
            .bind(Uuid::new_v4()).bind(r.source_id).bind(r.generation).bind(if same_generation {previous}else{0}).bind(r.end).bind(reason).bind(&fence.policy_epochs).bind(admission).execute(&mut *a.tx).await?;
        sqlx::query("UPDATE memory_capture_sources SET cursor=$2,generation=$3,fence=$4,last_seen=clock_timestamp() WHERE id=$1")
            .bind(r.source_id).bind(r.end).bind(r.generation).bind(current).execute(&mut *a.tx).await?;
        a.commit().await?;
        Ok(Boundary {
            version: VERSION,
            source_id: r.source_id,
            admission_id: admission,
            generation: r.generation,
            start,
            end: r.end,
            policy_epochs: fence.policy_epochs.clone(),
            deletion_watermark: fence.deletion_watermark,
            expires_at: expires.unix_timestamp(),
            reason: reason.into(),
        })
    }
    pub async fn capabilities(&self, scope: &Scope, fence: &Fence, source: Uuid) -> Result<Value> {
        let mut a = self.store.access(scope, fence, "recall", false).await?;
        let row=sqlx::query("SELECT session_id,client_version,fence,last_seen>clock_timestamp()-interval '60 seconds' AS fresh,internal,excluded,erased FROM memory_capture_sources WHERE id=$1 AND binding_id=$2 AND actor_id=$3")
            .bind(source).bind(scope.binding_id).bind(scope.actor_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        let fresh = row.try_get::<Option<bool>, _>("fresh")?.unwrap_or(false)
            && row.try_get::<Option<Value>, _>("fence")? == Some(serde_json::to_value(fence)?);
        let result = json!({"version":VERSION,"component_id":source,"session_id":row.try_get::<Option<Uuid>,_>("session_id")?,"state":if row.try_get::<i32,_>("client_version")?!=VERSION as i32 {"unsupported"}else if fresh {"verified"}else{"stale"},"policy_epochs":fence.policy_epochs,"server_enforced":true,"inventory_complete":false,"expires_at":(OffsetDateTime::now_utc()+time::Duration::seconds(60)).unix_timestamp(),"recall_allowed":row.try_get::<i32,_>("client_version")?==VERSION as i32&&a.effective_mode()!=Mode::Off&&!row.try_get::<bool,_>("internal")?&&!row.try_get::<bool,_>("erased")?,"capture_allowed":!scope.read_only&&scope.capabilities.iter().any(|c| c=="remember")&&row.try_get::<i32,_>("client_version")?==VERSION as i32&&a.effective_mode()==Mode::Learn&&!fence.paused&&!row.try_get::<bool,_>("excluded")?&&!row.try_get::<bool,_>("internal")?&&!row.try_get::<bool,_>("erased")?});
        a.commit().await?;
        Ok(result)
    }
}
