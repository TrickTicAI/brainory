//! Compare authorized rankings, never cosine values across incompatible spaces.
use super::*;
impl Reindex {
    async fn shadow_plan(
        &self,
        a: &mut Access,
        request: &ShadowRequest,
    ) -> Result<(
        Value,
        Vec<source::Source>,
        VectorSpace,
        VectorSpace,
        Work,
        bool,
    )> {
        if request.query.trim().is_empty()
            || request.query.len() > 8192
            || !(1..=20).contains(&request.top_k)
        {
            return Err(Error::Invalid);
        }
        let row=sqlx::query("SELECT space_id,selection FROM memory_embedding_reindexes WHERE id=$1 AND binding_id=$2 AND actor_id=$3 AND state='ready'")
            .bind(request.reindex_id).bind(a.scope.binding_id).bind(a.scope.actor_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::Conflict)?;
        let selection: Selection = serde_json::from_value(
            row.try_get::<Option<Value>, _>("selection")?
                .ok_or(Error::Conflict)?,
        )?;
        let sources = source::manifest(a, &selection)
            .await?
            .into_iter()
            .map(|(s, _)| s)
            .collect::<Vec<_>>();
        if sources.is_empty() || sources.iter().map(|s| s.refs.len()).sum::<usize>() > 100 {
            return Err(Error::Quota);
        }
        let pointer = Self::pointer(a).await?;
        let old = self.space(a, pointer.0.ok_or(Error::Conflict)?).await?;
        let target = self.space(a, row.try_get("space_id")?).await?;
        if old.id == target.id {
            return Err(Error::Conflict);
        }
        let context = self
            .context(a, &sources, &target.assignment, target.assignment_revision)
            .await?;
        let mut maximum = Some(0u64);
        let sensitivities = sources
            .iter()
            .map(|s| s.sensitivity.clone())
            .collect::<Vec<_>>();
        let egress = &context["egress"];
        let mut allowed = egress.as_array().is_some_and(|e| {
            e[1] == true
                && (e[2] == true
                    || [&old, &target].iter().all(|s| {
                        s.assignment.placement
                            != memory_protocol::memory::providers::Placement::Cloud
                    }))
        });
        for space in [&old, &target] {
            let attempts = self
                .providers
                .embedding_admission(a, &space.assignment, &sensitivities)
                .await;
            allowed &= attempts.is_ok();
            let input = json!({"texts":[request.query],"purpose":"query","dimensions":space.encoding.dimensions});
            allowed &= self.providers.embedding_sends(&space.assignment, &input);
            maximum = maximum.and_then(|m| {
                self.providers
                    .embedding_estimate(&space.assignment, &input)
                    .and_then(|n| {
                        n.checked_mul(u64::from(*attempts.as_ref().unwrap_or(&1)))
                            .and_then(|n| m.checked_add(n))
                    })
            });
        }
        let work=Work { eligible_items:sources.len(),already_indexed:0,provider_calls:2,
            estimated_input_tokens:2*request.query.len().div_ceil(4) as u64,
            cost:maximum.map_or(Cost::Unknown,|microusd|Cost::Estimated{microusd}),maximum_cost_microusd:maximum,
            unknowns:vec!["Rank overlap is comparison evidence, not a precision or usefulness qualification.".into(),
                "Exact tokenization, final charge and immutable provider weight revisions are unknown.".into()] };
        let context =
            json!({"base":context,"old":old,"target":target,"selection":selection,"work":work});
        Ok((context, sources, old, target, work, allowed))
    }
    pub(super) async fn shadow_preview(
        &self,
        a: &mut Access,
        request: ShadowRequest,
    ) -> Result<Value> {
        let (context, _, old, target, work, allowed) = self.shadow_plan(a, &request).await?;
        let id = Uuid::new_v4();
        let digest = mac(
            a.secret,
            &json!({"kind":"shadow","request":request,"context":context}),
        )?;
        let expiry: time::OffsetDateTime =
            sqlx::query_scalar("SELECT clock_timestamp()+interval '10 minutes'")
                .fetch_one(&mut *a.tx)
                .await?;
        let response = json!({"id":id,"revision":1,"digest":digest,"expires_at":crate::memory::store::items::formatted(expiry),
            "old_space":old.id,"target_space":target.id,"work":work,"activation_allowed":allowed,
            "message":"Review this bounded comparison's cost and scope. It sends the reviewed query to each approved space independently; it does not switch reads."});
        sqlx::query("INSERT INTO memory_embedding_previews(id,binding_id,actor_id,kind,request,context,digest,response,expires_at) VALUES($1,$2,$3,'shadow',$4,$5,$6,$7,$8)")
            .bind(id).bind(a.scope.binding_id).bind(a.scope.actor_id).bind(serde_json::to_value(request)?).bind(context).bind(digest).bind(&response).bind(expiry).execute(&mut *a.tx).await?;
        Ok(response)
    }
    pub(super) async fn start_shadow(&self, a: &mut Access, confirm: Confirm) -> Result<Value> {
        let (request, old_context, _) = self.checked_preview(a, &confirm, "shadow").await?;
        let request: ShadowRequest = serde_json::from_value(request)?;
        let (context, sources, old, target, _, allowed) = self.shadow_plan(a, &request).await?;
        if old_context != context {
            return Err(Error::Conflict);
        }
        if !allowed {
            return Err(Error::Denied);
        }
        if let Some(id) = sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM memory_embedding_shadows WHERE preview_id=$1",
        )
        .bind(confirm.preview_id)
        .fetch_optional(&mut *a.tx)
        .await?
        {
            return self.shadow_status(a, id).await;
        }
        let id = Uuid::new_v4();
        let selection: Selection = serde_json::from_value(context["selection"].clone())?;
        let mut reference = reference(
            a,
            &selection,
            context["base"]["egress"][0].as_i64().ok_or(Error::Denied)?,
        );
        reference.sources = sources.iter().flat_map(|s| s.refs.clone()).collect();
        sqlx::query("INSERT INTO memory_embedding_shadows(id,binding_id,actor_id,reindex_id,old_space,target_space,reference,query,top_k,preview_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)")
            .bind(id).bind(a.scope.binding_id).bind(a.scope.actor_id).bind(request.reindex_id).bind(old.id).bind(target.id).bind(serde_json::to_value(&reference)?).bind(request.query).bind(i32::from(request.top_k)).bind(confirm.preview_id).execute(&mut *a.tx).await?;
        let job = queue::insert(
            &mut a.tx,
            &reference,
            serde_json::to_value(queue::Task::Shadow { shadow_id: id })?,
            id,
            None,
        )
        .await?;
        sqlx::query("UPDATE memory_embedding_shadows SET job_id=$2 WHERE id=$1")
            .bind(id)
            .bind(job)
            .execute(&mut *a.tx)
            .await?;
        self.shadow_status(a, id).await
    }
    pub(super) async fn shadow_status(&self, a: &mut Access, id: Uuid) -> Result<Value> {
        let row=sqlx::query("SELECT s.*,j.state,j.reason,s.created_at>clock_timestamp()-interval '15 minutes' AS unexpired FROM memory_embedding_shadows s JOIN memory_jobs j ON j.id=s.job_id WHERE s.id=$1 AND s.binding_id=$2 AND s.actor_id=$3")
            .bind(id).bind(a.scope.binding_id).bind(a.scope.actor_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        let captured: Option<Reference> = row
            .try_get::<Option<Value>, _>("reference")?
            .map(serde_json::from_value)
            .transpose()?;
        let current = row.try_get::<bool, _>("unexpired")?
            && captured.is_some_and(|r| r.scope == a.scope && r.fence == a.fence);
        let state: String = row.try_get("state")?;
        let result: Option<Value> = if current {
            row.try_get("result")?
        } else {
            None
        };
        Ok(
            json!({"id":id,"revision":row.try_get::<i64,_>("revision")?,"state":if current {state.as_str()} else {"needs_refresh"},
            "reason":row.try_get::<Option<String>,_>("reason")?,"phase":row.try_get::<i32,_>("phase")?,
            "old_space":row.try_get::<Uuid,_>("old_space")?,"target_space":row.try_get::<Uuid,_>("target_space")?,
            "result":result,"query_retention":"Ephemeral until expiry or invalidation; raw query is not returned in status."}),
        )
    }
    pub(super) async fn commit_shadow(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        reference: &Reference,
        id: Uuid,
        phase: i32,
        space: &VectorSpace,
        vector: &[f64],
    ) -> Result<()> {
        let row=sqlx::query("SELECT old_space,target_space,old_vector,top_k FROM memory_embedding_shadows WHERE id=$1 AND binding_id=$2 AND actor_id=$3 AND phase=$4 AND reference=$5 AND query IS NOT NULL FOR UPDATE")
            .bind(id).bind(reference.scope.binding_id).bind(reference.scope.actor_id).bind(phase).bind(serde_json::to_value(reference)?).fetch_optional(&mut **tx).await?.ok_or(Error::Conflict)?;
        let old: Uuid = row.try_get("old_space")?;
        let target: Uuid = row.try_get("target_space")?;
        if space.id != if phase == 0 { old } else { target } {
            return Err(Error::Conflict);
        }
        if phase == 0 {
            sqlx::query("UPDATE memory_embedding_shadows SET old_vector=$2,phase=1,revision=revision+1 WHERE id=$1").bind(id).bind(vector).execute(&mut **tx).await?;
        } else {
            let old_vector: Vec<f64> = row
                .try_get::<Option<Vec<f64>>, _>("old_vector")?
                .ok_or(Error::Conflict)?;
            let old_space: Value =
                sqlx::query_scalar("SELECT model_space FROM memory_embedding_spaces WHERE id=$1")
                    .bind(old)
                    .fetch_one(&mut **tx)
                    .await?;
            let old_rank = rank(
                tx,
                reference,
                &old_space,
                &old_vector,
                row.try_get("top_k")?,
            )
            .await?;
            let new_rank = rank(
                tx,
                reference,
                &serde_json::to_value(&space.encoding)?,
                vector,
                row.try_get("top_k")?,
            )
            .await?;
            let common = old_rank
                .iter()
                .filter(|(id, _)| new_rank.iter().any(|(n, _)| n == id))
                .count();
            let result = json!({"old":{"space":old,"ranked":old_rank},"target":{"space":target,"ranked":new_rank},
                "common_items":common,"compared_sources":reference.sources.iter().map(|s|&s.id).collect::<std::collections::BTreeSet<_>>().len(),
                "quality":"unqualified","message":"Review source/rank changes and abstention on a qualified corpus before accepting a new default. Scores from the two spaces are not comparable."});
            sqlx::query("UPDATE memory_embedding_shadows SET phase=2,result=$2,old_vector=NULL,query=NULL,revision=revision+1 WHERE id=$1").bind(id).bind(result).execute(&mut **tx).await?;
        }
        Ok(())
    }
}
async fn rank(
    tx: &mut Transaction<'static, Postgres>,
    reference: &Reference,
    space: &Value,
    vector: &[f64],
    limit: i32,
) -> Result<Vec<(String, f64)>> {
    let ids = reference
        .sources
        .iter()
        .map(|s| s.id.clone())
        .collect::<Vec<_>>();
    let rows:Vec<(Value,Option<f64>)>=sqlx::query_as("SELECT v.payload,memory_retrieval_cosine(e.embedding,$5::double precision[]) FROM memory_item_versions v JOIN memory_retrieval_vectors e ON e.tenant_id=v.tenant_id AND e.item_id=v.id AND e.item_revision=v.revision AND e.model_space=$4 WHERE v.tenant_id=$1 AND v.binding_id=$2 AND v.id=ANY($3) AND v.payload IS NOT NULL AND v.is_latest AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=v.tenant_id AND f.lineage_id=v.lineage_id)")
        .bind(reference.scope.tenant_id).bind(reference.scope.binding_id).bind(ids).bind(space).bind(vector).fetch_all(&mut **tx).await?;
    let selection = domain::policy::Selection {
        business_context_id: crate::memory::domain::policy::business_context(&reference.scope),
        workspace_id: reference.workspace_id,
        observation_id: reference.observation_id,
        include_historical_workspaces: false,
    };
    let mut ranked = Vec::new();
    for (value, score) in rows {
        let r: Record = serde_json::from_value(value)?;
        if reference.scope.sensitivities.contains(&r.sensitivity)
            && domain::policy::recallable(&r, &selection, time::OffsetDateTime::now_utc())
        {
            if let Some(score) = score.filter(|n| n.is_finite()) {
                ranked.push((r.id, score));
            }
        }
    }
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    ranked.truncate(limit as usize);
    Ok(ranked)
}
