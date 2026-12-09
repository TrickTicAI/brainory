//! Space-specific vector effects and an atomic, reversible read pointer.
use super::*;
impl Reindex {
    pub(super) async fn switch_digest(
        &self,
        a: &mut Access,
        id: Uuid,
        space: &VectorSpace,
        sources: &[source::Source],
    ) -> Result<String> {
        let pointer = Self::pointer(a).await?;
        mac(
            a.secret,
            &json!({"purpose":"embedding-read-switch.v1","reindex":id,"space":space,
            "sources":sources,"pointer":pointer,"scope":a.scope,"fence":a.fence}),
        )
    }
    pub(super) async fn switch(
        &self,
        a: &mut Access,
        revision: i64,
        request: Switch,
        rollback: bool,
    ) -> Result<Value> {
        let pointer = Self::pointer(a).await?;
        if pointer.2 != revision || rollback && pointer.1 != Some(request.space_id) {
            return Err(Error::Conflict);
        }
        let row=sqlx::query("SELECT space_id,selection,state FROM memory_embedding_reindexes WHERE id=$1 AND binding_id=$2 AND actor_id=$3 FOR UPDATE")
            .bind(request.reindex_id).bind(a.scope.binding_id).bind(a.scope.actor_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        if row.try_get::<Uuid, _>("space_id")? != request.space_id
            || row.try_get::<String, _>("state")? != "ready"
        {
            return Err(Error::Conflict);
        }
        let selection: Selection = serde_json::from_value(
            row.try_get::<Option<Value>, _>("selection")?
                .ok_or(Error::Conflict)?,
        )?;
        let space = self.space(a, request.space_id).await?;
        let sources = source::manifest(a, &selection).await?;
        if self
            .switch_digest(
                a,
                request.reindex_id,
                &space,
                &sources.iter().map(|(s, _)| s.clone()).collect::<Vec<_>>(),
            )
            .await?
            != request.digest
        {
            return Err(Error::Conflict);
        }
        // A partial item selection cannot silently become the project's default.
        // Oversized items are the one recorded exception: they are never
        // embedded, and hybrid recall keeps finding them lexically.
        let mut full = selection.clone();
        full.item_ids.clear();
        for (s, _) in source::manifest(a, &full).await? {
            if !source::oversized(&s) && !source::indexed(a, &s, &space.encoding).await? {
                return Err(Error::Conflict);
            }
        }
        self.providers
            .embedding_admission(a, &space.assignment, &a.scope.sensitivities.clone())
            .await?;
        if let Some(old) = pointer.0.filter(|old| *old != request.space_id) {
            let shadow = request.shadow_id.ok_or(Error::Conflict)?;
            let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_embedding_shadows WHERE id=$1 AND binding_id=$2 AND actor_id=$3 AND phase=2 AND result IS NOT NULL AND created_at>clock_timestamp()-interval '15 minutes' AND ((old_space=$4 AND target_space=$5) OR (old_space=$5 AND target_space=$4)) AND reference->'scope'=$6 AND reference->'fence'=$7)")
                .bind(shadow).bind(a.scope.binding_id).bind(a.scope.actor_id).bind(old).bind(request.space_id).bind(serde_json::to_value(&a.scope)?).bind(serde_json::to_value(&a.fence)?).fetch_one(&mut *a.tx).await?;
            if !valid {
                return Err(Error::Conflict);
            }
        }
        sqlx::query("INSERT INTO memory_embedding_reads(binding_id,space_id,previous_space_id,revision) VALUES($1,$2,$3,$4) ON CONFLICT(binding_id) DO UPDATE SET space_id=excluded.space_id,previous_space_id=excluded.previous_space_id,revision=excluded.revision")
            .bind(a.scope.binding_id).bind(request.space_id).bind(pointer.0).bind(revision+1).execute(&mut *a.tx).await?;
        sqlx::query("INSERT INTO memory_retrieval_config(binding_id,model_space,provider_allowed,cloud_allowed) VALUES($1,$2,true,$3) ON CONFLICT(binding_id) DO UPDATE SET model_space=excluded.model_space,provider_allowed=true,cloud_allowed=excluded.cloud_allowed")
            .bind(a.scope.binding_id).bind(serde_json::to_value(&space.encoding)?).bind(space.assignment.placement==memory_protocol::memory::providers::Placement::Cloud).execute(&mut *a.tx).await?;
        Ok(
            json!({"id":request.space_id,"revision":revision+1,"read_space":request.space_id,"previous_space":pointer.0,
            "message":"The selected read space is active. Source permissions and deletion fences still apply to both indexes."}),
        )
    }
}
pub(super) async fn vector(
    tx: &mut Transaction<'static, Postgres>,
    reference: &Reference,
    space: &VectorSpace,
    source: &source::Source,
    embedding: &[f64],
) -> Result<()> {
    let mut checked = embedding.to_vec();
    embeddings::space::vector(&mut checked, space.encoding.dimensions)?;
    let model_space = serde_json::to_value(&space.encoding)?;
    sqlx::query("INSERT INTO memory_embedding_vector_lineage(tenant_id,item_id,model_space,binding_id,space_id,item_revision,lineage,incarnations,applicability,policy_epochs,permission_revision,deletion_watermark) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) ON CONFLICT(tenant_id,item_id,model_space) DO UPDATE SET space_id=excluded.space_id,item_revision=excluded.item_revision,lineage=excluded.lineage,incarnations=excluded.incarnations,applicability=excluded.applicability,policy_epochs=excluded.policy_epochs,permission_revision=excluded.permission_revision,deletion_watermark=excluded.deletion_watermark")
        .bind(reference.scope.tenant_id).bind(&source.id).bind(&model_space).bind(reference.scope.binding_id).bind(space.id).bind(source.revision).bind(source.lineage).bind(&source.incarnations).bind(&source.applicability).bind(&reference.fence.policy_epochs).bind(reference.fence.permission_revision).bind(reference.fence.deletion_watermark).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO memory_retrieval_vectors(tenant_id,item_id,item_revision,model_space,embedding) VALUES($1,$2,$3,$4,$5) ON CONFLICT(tenant_id,item_id,model_space) DO UPDATE SET item_revision=excluded.item_revision,embedding=excluded.embedding")
        .bind(reference.scope.tenant_id).bind(&source.id).bind(source.revision).bind(model_space).bind(checked).execute(&mut **tx).await?;
    Ok(())
}
