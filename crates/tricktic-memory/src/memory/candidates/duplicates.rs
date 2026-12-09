use super::*;
impl Access {
    pub(in crate::memory) async fn duplicate_target(
        &mut self,
        r: &Record,
    ) -> Result<Option<Target>> {
        self.duplicate_target_matching(r, false).await
    }
    pub(in crate::memory) async fn exact_duplicate_target(
        &mut self,
        r: &Record,
    ) -> Result<Option<Target>> {
        self.duplicate_target_matching(r, true).await
    }
    async fn duplicate_target_matching(
        &mut self,
        r: &Record,
        exact_only: bool,
    ) -> Result<Option<Target>> {
        let values:Vec<Value>=sqlx::query_scalar("SELECT payload FROM memory_item_versions v WHERE binding_id=$1 AND tenant_id=$2 AND is_latest AND status='active' AND payload IS NOT NULL AND sensitivity=$3 AND payload->'applicability'=$4 AND payload->>'kind' IN ('semantic','note') AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=v.tenant_id AND f.lineage_id=v.lineage_id) ORDER BY (payload->>'content'=$5) DESC,ts_rank(to_tsvector('simple',payload->>'content'),plainto_tsquery('simple',$5)) DESC,id LIMIT 200")
            .bind(self.scope.binding_id).bind(self.scope.tenant_id).bind(&r.sensitivity).bind(json!(r.applicability)).bind(&r.content).fetch_all(&mut *self.tx).await?;
        for value in values {
            let candidate: Record = serde_json::from_value(value)?;
            self.authorize_record(&candidate)?;
            // Rehydrate all source/erasure constraints, including revoked history.
            let row = match self.stored(&candidate.id).await {
                Ok(row) => row,
                Err(Error::NotFound | Error::Denied) => continue,
                Err(error) => return Err(error),
            };
            match self.hydrate(row).await {
                Ok(_) => {}
                Err(Error::NotFound | Error::Denied) => continue,
                Err(error) => return Err(error),
            }
            if !crate::memory::jobs::processing::consolidation::formation::compatible(r, &candidate)
                || r.entity_id != candidate.entity_id
                || r.attribute_key != candidate.attribute_key
                || r.kind != candidate.kind
            {
                continue;
            }
            if !crate::memory::quality::criteria::memory_duplicate_identifiers_match(
                &r.content,
                &candidate.content,
            ) {
                continue;
            }
            // Whitespace can carry code/procedure meaning; only identical
            // assertions may bypass correction judgment.
            let exact =
                crate::memory::jobs::processing::consolidation::formation::exact(r, &candidate)
                    && r.title == candidate.title
                    && r.summary == candidate.summary
                    && r.valid_until == candidate.valid_until
                    && r.expires_at == candidate.expires_at
                    && r.tags == candidate.tags;
            if exact
                || (!exact_only
                    && crate::memory::jobs::processing::consolidation::reconcile::similarity(
                        &r.content,
                        &candidate.content,
                    ) >= crate::memory::quality::criteria::MEMORY_DUPLICATE_SIMILARITY_THRESHOLD)
            {
                return Ok(Some(Target {
                    id: candidate.id,
                    revision: candidate.revision,
                }));
            }
        }
        Ok(None)
    }
}
