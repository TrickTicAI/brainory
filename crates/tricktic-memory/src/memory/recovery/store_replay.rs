use super::*;

impl FixtureRecoveryStore {
    /// Internal consumer of the coordinator's independently verified log. No
    /// preview recreation, producer credentials or new deletion scope is forged.
    /// Existing immutable fence rows are compared, never removed/reinserted.
    pub(super) async fn replay_local(&self, intent: &Intent, prepared: &Head) -> Result<()> {
        intent.validate()?;
        let seq = self.prepared(prepared)?;
        if intent.source_incarnations.len() > 1 || intent.lineages.is_empty() {
            return Err(Error::Incomplete);
        }
        let mut a = self.access().await?;
        self.state(&mut a).await?;
        // A restore can contain extra dependencies absent from the confirmed
        // independent intent. Do not silently broaden or partially apply it.
        let extra:bool=sqlx::query_scalar("WITH RECURSIVE closure(id) AS (SELECT unnest($2::uuid[]) UNION SELECT d.child FROM memory_item_derivations d JOIN closure c ON c.id=d.parent WHERE d.tenant_id=$1) SELECT EXISTS(SELECT 1 FROM closure WHERE NOT id=ANY($2))")
            .bind(self.scope.tenant_id).bind(&intent.lineages).fetch_one(&mut *a.tx).await.map_err(db)?;
        let foreign:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_versions WHERE tenant_id=$1 AND lineage_id=ANY($2) AND (binding_id<>$3 OR NOT sensitivity=ANY($4)))")
            .bind(self.scope.tenant_id).bind(&intent.lineages).bind(self.scope.binding_id).bind(&self.scope.sensitivities).fetch_one(&mut *a.tx).await.map_err(db)?;
        let source_extra:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_sources s JOIN memory_item_versions v ON v.tenant_id=s.tenant_id AND v.id=s.item_id WHERE s.tenant_id=$1 AND s.incarnation_id=ANY($2) AND (NOT v.lineage_id=ANY($3) OR v.binding_id<>$4 OR NOT v.sensitivity=ANY($5)))")
            .bind(self.scope.tenant_id).bind(&intent.source_incarnations).bind(&intent.lineages).bind(self.scope.binding_id).bind(&self.scope.sensitivities).fetch_one(&mut *a.tx).await.map_err(db)?;
        if extra || foreign || source_extra {
            return Err(Error::Incomplete);
        }
        let source = intent.source_incarnations.first().copied();
        let existing:Vec<(Uuid,i64,Option<Uuid>)>=sqlx::query_as("SELECT lineage_id,ledger_seq,source_incarnation FROM memory_item_erasure_fences WHERE binding_id=$1 AND job_id=$2 ORDER BY lineage_id")
            .bind(self.scope.binding_id).bind(intent.job_id).fetch_all(&mut *a.tx).await.map_err(db)?;
        if existing.iter().any(|(lineage, sequence, incarnation)| {
            !intent.lineages.contains(lineage) || *sequence != seq || *incarnation != source
        }) {
            return Err(Error::Integrity);
        }
        let mut changed = false;
        for lineage in &intent.lineages {
            if existing.iter().any(|(id, _, _)| id == lineage) {
                continue;
            }
            sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id,source_incarnation) VALUES($1,$2,$3,$4,$5,$6)")
                .bind(self.scope.tenant_id).bind(self.scope.binding_id).bind(intent.job_id).bind(seq).bind(lineage).bind(source).execute(&mut *a.tx).await.map_err(db)?;
            changed = true;
        }
        if let Some(receipt) = self.stored_receipt(&mut a, intent).await? {
            if !receipt.matches(intent, prepared) {
                return Err(Error::Integrity);
            }
        } else {
            self.insert_receipt(&mut a, intent, prepared).await?;
            changed = true;
        }
        if seq > a.fence.deletion_watermark {
            sqlx::query(
                "UPDATE memory_item_store_state SET deletion_watermark=$2 WHERE binding_id=$1",
            )
            .bind(self.scope.binding_id)
            .bind(seq)
            .execute(&mut *a.tx)
            .await
            .map_err(db)?;
            changed = true;
        }
        if changed {
            sqlx::query("DELETE FROM memory_item_previews WHERE binding_id=$1")
                .bind(self.scope.binding_id)
                .execute(&mut *a.tx)
                .await
                .map_err(db)?;
            a.advance().await.map_err(item)?;
        }
        a.commit().await.map_err(item)?;
        // Recheck the exact persisted independent receipt and closed generation,
        // then share the CLI's concrete verify-first local-family composition.
        let mut a = self.access().await?;
        let before = self.context_in(&mut a).await?;
        if !self
            .stored_receipt(&mut a, intent)
            .await?
            .is_some_and(|r| r.matches(intent, prepared))
        {
            return Err(Error::Integrity);
        }
        a.commit().await.map_err(item)?;
        super::super::local_families::LocalFamilies::fixture(self.pool.clone())
            .reconcile_job(&self.scope, &before.fence, intent.job_id)
            .await
            .map_err(local_error)?;
        let mut a = self.access().await?;
        if self.context_in(&mut a).await? != before
            || !self
                .stored_receipt(&mut a, intent)
                .await?
                .is_some_and(|r| r.matches(intent, prepared))
        {
            return Err(Error::Changed);
        }
        a.commit().await.map_err(item)
    }
}
