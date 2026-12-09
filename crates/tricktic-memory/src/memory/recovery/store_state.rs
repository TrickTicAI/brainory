use super::*;

impl FixtureRecoveryStore {
    pub(super) async fn require_closed(&self, a: &mut Access) -> Result<()> {
        let ready: bool = sqlx::query_scalar(
            "SELECT restore_ready FROM memory_item_store_state WHERE binding_id=$1",
        )
        .bind(self.scope.binding_id)
        .fetch_one(&mut *a.tx)
        .await
        .map_err(db)?;
        if ready || a.fence.mode != Mode::Off || !a.fence.paused {
            return Err(Error::Incomplete);
        }
        Ok(())
    }
    pub(super) async fn state(&self, a: &mut Access) -> Result<(u64, Head)> {
        self.require_closed(a).await?;
        let row=sqlx::query("SELECT identity,restore_id,inventory_revision,applied_sequence,applied_digest FROM memory_recovery_state WHERE binding_id=$1 FOR UPDATE")
            .bind(self.scope.binding_id).fetch_optional(&mut *a.tx).await.map_err(db)?.ok_or(Error::Unavailable)?;
        if row.try_get::<Value, _>("identity").map_err(db)? != json!(self.identity)
            || row.try_get::<Uuid, _>("restore_id").map_err(db)? != self.restore_id
        {
            return Err(Error::Integrity);
        }
        Ok((
            u64::try_from(row.try_get::<i64, _>("inventory_revision").map_err(db)?)
                .map_err(|_| Error::Integrity)?,
            Head {
                identity: self.identity.clone(),
                sequence: u64::try_from(row.try_get::<i64, _>("applied_sequence").map_err(db)?)
                    .map_err(|_| Error::Integrity)?,
                digest: row
                    .try_get::<Vec<u8>, _>("applied_digest")
                    .map_err(db)?
                    .try_into()
                    .map_err(|_| Error::Integrity)?,
            },
        ))
    }
    pub(super) async fn context_in(&self, a: &mut Access) -> Result<Context> {
        let (inventory_revision, applied) = self.state(a).await?;
        Ok(Context {
            restore_id: self.restore_id,
            identity: self.identity.clone(),
            fence: a.fence.clone(),
            inventory_revision,
            required_families: REQUIRED_FAMILIES.iter().map(|s| (*s).into()).collect(),
            barrier_closed: true,
            applied,
        })
    }
    pub(super) async fn checkpoint_local(&self, context: &Context, head: &Head) -> Result<()> {
        let mut a = self.access().await?;
        if self.context_in(&mut a).await? != *context || head.identity != self.identity {
            return Err(Error::Changed);
        }
        if head.sequence < context.applied.sequence
            || (head.sequence == context.applied.sequence && head != &context.applied)
        {
            return Err(Error::Integrity);
        }
        // Only the coordinator calls this after independently rechecking the
        // ledger and complete family proofs. This local applied watermark is
        // never proof of latestness or family closure and cannot open serving.
        sqlx::query("UPDATE memory_recovery_state SET applied_sequence=$2,applied_digest=$3 WHERE binding_id=$1")
            .bind(self.scope.binding_id).bind(i64::try_from(head.sequence).map_err(|_|Error::Bound)?).bind(head.digest.as_slice()).execute(&mut *a.tx).await.map_err(db)?;
        a.commit().await.map_err(item)
    }
}
