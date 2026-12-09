use super::*;
use memory_protocol::memory::Mode;
use std::collections::BTreeSet;

fn validate(context: &Context, snapshot: &ledger::Snapshot) -> Result<()> {
    let required: BTreeSet<_> = context
        .required_families
        .iter()
        .map(String::as_str)
        .collect();
    if !context.barrier_closed
        || context.restore_id.is_nil()
        || context.identity != snapshot.head.identity
        || context.inventory_revision == 0
        || context.fence.mode != Mode::Off
        || !context.fence.paused
        || context.required_families.len() > 64
        || required.len() != context.required_families.len()
        || context
            .required_families
            .iter()
            .any(|s| s.is_empty() || s.len() > 80)
        || REQUIRED_FAMILIES.iter().any(|s| !required.contains(s))
    {
        return Err(Error::Incomplete);
    }
    if !snapshot.contains(&context.applied) {
        return Err(Error::Integrity);
    }
    Ok(())
}

fn same_restore(before: &Context, after: &Context) -> bool {
    let mut permitted = before.clone();
    permitted.fence.deletion_watermark = after.fence.deletion_watermark;
    permitted == *after && after.fence.deletion_watermark >= before.fence.deletion_watermark
}

impl Coordinator {
    /// Reconcile under a closed barrier and return an observation only. No
    /// ordinary API/worker/index/client can be activated by this method.
    pub async fn reconcile(&self) -> Result<Report> {
        tokio::time::timeout(DEADLINE, self.reconcile_inner())
            .await
            .map_err(|_| Error::Unavailable)?
    }

    async fn reconcile_inner(&self) -> Result<Report> {
        let snapshot = self.scan().await?;
        if snapshot.prepared.values().any(|p| p.committed.is_none()) {
            return Err(Error::Ambiguous);
        }
        let initial = self.store.context().await?;
        validate(&initial, &snapshot)?;
        // Reapply the entire bounded independently verified prefix, including
        // records at/before the restored checkpoint. A matching DB checkpoint
        // cannot prove its copied payload/fence rows were restored consistently.
        // The local replay port must deduplicate by exact ledger identity/hash.
        let mut intents: Vec<_> = snapshot.prepared.values().collect();
        intents.sort_by_key(|p| p.committed.as_ref().map(|h| h.sequence));
        for prepared in intents {
            self.store.replay(&prepared.intent, &prepared.head).await?;
            if !same_restore(&initial, &self.store.context().await?) {
                return Err(Error::Changed);
            }
        }
        let current = self.store.context().await?;
        validate(&current, &snapshot)?;
        if !same_restore(&initial, &current) {
            return Err(Error::Changed);
        }
        let highest = snapshot
            .prepared
            .values()
            .map(|p| p.head.sequence)
            .max()
            .unwrap_or(0);
        if u64::try_from(current.fence.deletion_watermark).ok() != Some(highest) {
            return Err(Error::Incomplete);
        }
        for family in &current.required_families {
            let proof = self
                .store
                .verify_family(family, &current, &snapshot.head)
                .await?;
            if proof.family != *family
                || proof.context != current
                || proof.head != snapshot.head
                || proof.disposition == Disposition::Pending
            {
                return Err(Error::Incomplete);
            }
        }
        if self.store.context().await? != current || self.ledger.head().await? != snapshot.head {
            return Err(Error::Changed);
        }
        self.store.checkpoint(&current, &snapshot.head).await?;
        let mut expected = current.clone();
        expected.applied = snapshot.head.clone();
        if self.store.context().await? != expected || self.ledger.head().await? != snapshot.head {
            return Err(Error::Changed);
        }
        Ok(Report {
            checked_head: snapshot.head,
            restore_id: current.restore_id,
            inventory_revision: current.inventory_revision,
            verified_families: current.required_families.len(),
            barrier_remains_closed: true,
        })
    }
}
