use super::*;

impl Reindex {
    pub(super) async fn context(
        &self,
        a: &mut Access,
        sources: &[source::Source],
        model: &Model,
        revision: i64,
    ) -> Result<Value> {
        // Locked in the one order of `policy::shared`, the account's row first.
        let mut policies: Vec<(Uuid,i64)> = sqlx::query_as("SELECT scope_id,revision FROM memory_provider_policies WHERE tenant_id=$1 AND scope_id=ANY($2) ORDER BY scope_id<>$1,scope_id FOR SHARE")
            .bind(a.scope.tenant_id).bind(vec![a.scope.tenant_id,a.scope.binding_id]).fetch_all(&mut *a.tx).await?;
        // Stored previews compare this list, and they hold it by id.
        policies.sort_unstable();
        let egress: Option<(i64,bool,bool)> = sqlx::query_as("SELECT revision,model_allowed,cloud_allowed FROM memory_job_egress WHERE binding_id=$1 FOR SHARE")
            .bind(a.scope.binding_id).fetch_optional(&mut *a.tx).await?;
        let pointer = Self::pointer(a).await?;
        Ok(
            json!({"scope":a.scope,"fence":a.fence,"policies":policies,"egress":egress,
            "pointer":pointer,"assignment":model,"assignment_revision":revision,
            "sources":mac(a.secret,&serde_json::to_value(sources)?)?}),
        )
    }
    async fn plan(
        &self,
        a: &mut Access,
        request: &PreviewRequest,
    ) -> Result<(Model, Vec<(source::Source, Record)>, Value, Preview)> {
        let (revision, model) = self
            .providers
            .embedding_selection(a, request.space_id)
            .await?;
        if request.assignment_revision != revision {
            return Err(Error::Conflict);
        }
        let space = embeddings::space::validate(&model, revision)?;
        let sources = source::manifest(a, &request.selection).await?;
        let metadata = sources.iter().map(|(s, _)| s.clone()).collect::<Vec<_>>();
        let context = self.context(a, &metadata, &model, revision).await?;
        let sensitivity = metadata
            .iter()
            .map(|s| s.sensitivity.clone())
            .collect::<Vec<_>>();
        let admission = self
            .providers
            .embedding_admission(a, &model, &sensitivity)
            .await;
        let mut maximum = Some(0u64);
        let mut sendable = true;
        let mut calls = 0;
        let mut indexed = 0;
        let mut tokens = 0;
        let mut oversized = 0;
        for (s, r) in &sources {
            if source::oversized(s) {
                oversized += 1;
                continue;
            }
            if source::indexed(a, s, &space).await? {
                indexed += 1;
                continue;
            }
            calls += 1;
            tokens += s.bytes.div_ceil(4);
            let input = json!({"texts":[source::text(r)],"purpose":"document","dimensions":space.dimensions});
            sendable &= self.providers.embedding_sends(&model, &input);
            maximum = maximum.and_then(|m| {
                self.providers
                    .embedding_estimate(&model, &input)
                    .and_then(|n| {
                        n.checked_mul(u64::from(*admission.as_ref().unwrap_or(&1)))
                            .and_then(|n| m.checked_add(n))
                    })
            });
        }
        let egress = context["egress"].as_array().is_some_and(|v| {
            v[1] == true
                && (model.placement != memory_protocol::memory::providers::Placement::Cloud
                    || v[2] == true)
        });
        // No price is needed to start (ADR 0005); an unknown cost is said so.
        let allowed = admission.is_ok() && egress && sendable;
        let mut unknowns = vec!["Exact tokenization and final billed cost are unknown before execution.".into(),
            "The API contract revision is pinned; the provider does not expose an immutable weight revision.".into(),
            "Retrieval quality must be reviewed separately from a connection or vector-shape check.".into()];
        if maximum.is_none() {
            unknowns.push(
                "The provider lists no price for this model, so no cost can be estimated. The provider bills the calls at its own prices."
                    .into(),
            );
        }
        if oversized > 0 {
            unknowns.push(format!("{oversized} items exceed the safe input size. They are not truncated: they stay lexical-only and remain recallable by keyword."));
        }
        let preview = Preview { id:Uuid::new_v4(),revision:1,digest:String::new(),expires_at:String::new(),
            selection:request.selection.clone(),target:space,read_space:context["pointer"][0].as_str().and_then(|s|s.parse().ok()),
            work:Work { eligible_items:indexed+calls,already_indexed:indexed,provider_calls:calls,estimated_input_tokens:tokens,
                cost:maximum.map_or(Cost::Unknown,|microusd|Cost::Estimated{microusd}),maximum_cost_microusd:maximum,unknowns },
            activation_allowed:allowed,message:if allowed { "Review the scope and the cost estimate, then confirm this bounded backfill. The read-space selection stays unchanged." }
                else { "Activation is unavailable. Review the input limits, current policy, credentials and worker egress." }.into() };
        Ok((model, sources, context, preview))
    }
    pub(super) async fn preview(&self, a: &mut Access, request: PreviewRequest) -> Result<Value> {
        let (_, _, context, mut preview) = self.plan(a, &request).await?;
        let digest = mac(
            a.secret,
            &json!({"kind":"backfill","request":request,"context":context,"work":preview.work}),
        )?;
        let expiry: time::OffsetDateTime =
            sqlx::query_scalar("SELECT clock_timestamp()+interval '10 minutes'")
                .fetch_one(&mut *a.tx)
                .await?;
        preview.digest = digest.clone();
        preview.expires_at = crate::memory::store::items::formatted(expiry);
        let response = serde_json::to_value(&preview)?;
        sqlx::query("INSERT INTO memory_embedding_previews(id,binding_id,actor_id,kind,request,context,digest,response,expires_at) VALUES($1,$2,$3,'backfill',$4,$5,$6,$7,$8)")
            .bind(preview.id).bind(a.scope.binding_id).bind(a.scope.actor_id).bind(serde_json::to_value(request)?).bind(context).bind(digest).bind(&response).bind(expiry).execute(&mut *a.tx).await?;
        Ok(response)
    }
    pub(super) async fn checked_preview(
        &self,
        a: &mut Access,
        confirm: &Confirm,
        kind: &str,
    ) -> Result<(Value, Value, Value)> {
        if confirm.preview_revision != 1 {
            return Err(Error::Conflict);
        }
        let row=sqlx::query("SELECT request,context,digest,response FROM memory_embedding_previews WHERE id=$1 AND binding_id=$2 AND actor_id=$3 AND kind=$4 AND expires_at>clock_timestamp() FOR UPDATE")
            .bind(confirm.preview_id).bind(a.scope.binding_id).bind(a.scope.actor_id).bind(kind).fetch_optional(&mut *a.tx).await?.ok_or(Error::Conflict)?;
        if row.try_get::<Option<String>, _>("digest")?.as_deref() != Some(confirm.digest.as_str()) {
            return Err(Error::Conflict);
        }
        Ok((
            row.try_get::<Option<Value>, _>("request")?
                .ok_or(Error::Conflict)?,
            row.try_get::<Option<Value>, _>("context")?
                .ok_or(Error::Conflict)?,
            row.try_get("response")?,
        ))
    }
    pub(super) async fn activate(&self, a: &mut Access, confirm: Confirm) -> Result<Value> {
        let (request, old_context, old_response) =
            self.checked_preview(a, &confirm, "backfill").await?;
        let existing: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM memory_embedding_reindexes WHERE preview_id=$1")
                .bind(confirm.preview_id)
                .fetch_optional(&mut *a.tx)
                .await?;
        if let Some(id) = existing {
            return self.run_status(a, id).await;
        }
        let request: PreviewRequest = serde_json::from_value(request)?;
        let (model, sources, context, plan) = self.plan(a, &request).await?;
        if context != old_context || serde_json::to_value(&plan.work)? != old_response["work"] {
            return Err(Error::Conflict);
        }
        if !plan.activation_allowed {
            return Err(Error::Denied);
        }
        let candidate = Uuid::new_v4();
        let space:Uuid=sqlx::query_scalar("INSERT INTO memory_embedding_spaces(id,binding_id,assignment_revision,assignment,model_space) VALUES($1,$2,$3,$4,$5) ON CONFLICT(binding_id,assignment_revision) DO UPDATE SET id=memory_embedding_spaces.id RETURNING id")
            .bind(candidate).bind(a.scope.binding_id).bind(request.assignment_revision).bind(serde_json::to_value(&model)?).bind(serde_json::to_value(&plan.target)?).fetch_one(&mut *a.tx).await?;
        if self.space(a, space).await?.encoding != plan.target {
            return Err(Error::Conflict);
        }
        let id = Uuid::new_v4();
        let egress = context["egress"][0].as_i64().ok_or(Error::Denied)?;
        let reference = reference(a, &request.selection, egress);
        sqlx::query("INSERT INTO memory_embedding_reindexes(id,binding_id,actor_id,space_id,selection,reference,preview_id) VALUES($1,$2,$3,$4,$5,$6,$7)")
            .bind(id).bind(a.scope.binding_id).bind(a.scope.actor_id).bind(space).bind(serde_json::to_value(&request.selection)?).bind(serde_json::to_value(&reference)?).bind(confirm.preview_id).execute(&mut *a.tx).await?;
        for (ordinal, (s, _)) in sources.iter().enumerate() {
            let state = if source::indexed(a, s, &plan.target).await? {
                "indexed"
            } else if source::oversized(s) {
                "skipped"
            } else {
                "pending"
            };
            sqlx::query("INSERT INTO memory_embedding_work(reindex_id,ordinal,item_id,item_revision,lineage,incarnations,source,state) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
                .bind(id).bind(ordinal as i64).bind(&s.id).bind(s.revision).bind(s.lineage).bind(&s.incarnations).bind(serde_json::to_value(s)?).bind(state).execute(&mut *a.tx).await?;
        }
        queue::schedule(&mut a.tx, &reference, id, None).await?;
        self.run_status(a, id).await
    }
}
