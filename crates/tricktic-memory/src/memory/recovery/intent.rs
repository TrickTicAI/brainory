use super::*;

impl Coordinator {
    /// Only the exact persisted intent may resolve an ambiguous submission.
    /// This does not provision a ledger, choose a writer or authorize erasure.
    pub async fn accept(&self, intent: Intent) -> Result<LocalReceipt> {
        intent.validate()?;
        tokio::time::timeout(DEADLINE, self.accept_inner(intent))
            .await
            .map_err(|_| Error::Ambiguous)?
    }

    async fn accept_inner(&self, intent: Intent) -> Result<LocalReceipt> {
        if self.store.context().await?.identity != self.trust.minimum.identity {
            return Err(Error::Integrity);
        }
        let mut snapshot = self.scan().await?;
        let prepared = if let Some(previous) = snapshot.prepared.get(&intent.request_id) {
            if previous.intent != intent {
                return Err(Error::Integrity);
            }
            if previous.committed.is_some() {
                let receipt = self.store.receipt(&intent).await?.ok_or(Error::Ambiguous)?;
                if !receipt.matches(&intent, &previous.head) {
                    return Err(Error::Integrity);
                }
                if self.ledger.head().await? != snapshot.head {
                    return Err(Error::Changed);
                }
                return Ok(receipt);
            }
            previous.head.clone()
        } else {
            if snapshot.prepared.values().any(|p| p.committed.is_none()) {
                return Err(Error::Ambiguous);
            }
            if snapshot
                .prepared
                .values()
                .any(|p| p.intent.job_id == intent.job_id)
                || self.store.receipt(&intent).await?.is_some()
            {
                return Err(Error::Integrity);
            }
            self.store.authorize(&intent).await?;
            let prepared = self
                .append(&snapshot.head, Event::Prepared(Box::new(intent.clone())))
                .await?;
            snapshot = self.scan().await?;
            let current = snapshot
                .prepared
                .get(&intent.request_id)
                .ok_or(Error::Ambiguous)?;
            if current.intent != intent || current.head != prepared {
                return Err(Error::Integrity);
            }
            // Another exact retry may have finalized while our append reply
            // was in flight. Never append a second Committed at its new head.
            if current.committed.is_some() {
                let receipt = self.store.receipt(&intent).await?.ok_or(Error::Ambiguous)?;
                if !receipt.matches(&intent, &prepared) {
                    return Err(Error::Integrity);
                }
                if self.ledger.head().await? != snapshot.head {
                    return Err(Error::Changed);
                }
                return Ok(receipt);
            }
            prepared
        };

        let receipt = match self.store.receipt(&intent).await? {
            Some(receipt) => receipt,
            None => {
                self.store.authorize(&intent).await?;
                self.store
                    .commit(&intent, &prepared)
                    .await
                    .map_err(|_| Error::Ambiguous)?
            }
        };
        if !receipt.matches(&intent, &prepared) {
            return Err(Error::Ambiguous);
        }
        self.append(
            &snapshot.head,
            Event::Committed {
                request_id: intent.request_id,
                intent_digest: intent.digest(),
            },
        )
        .await?;
        let final_snapshot = self.scan().await?;
        if !final_snapshot
            .prepared
            .get(&intent.request_id)
            .is_some_and(|p| p.head == prepared && p.intent == intent && p.committed.is_some())
            || self.store.receipt(&intent).await? != Some(receipt.clone())
        {
            return Err(Error::Ambiguous);
        }
        Ok(receipt)
    }
}
