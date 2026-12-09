use super::*;
use memory_protocol::Uuid;
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Prepared {
    pub intent: Intent,
    pub head: Head,
    pub committed: Option<Head>,
}
pub(super) struct Snapshot {
    pub head: Head,
    pub prepared: BTreeMap<Uuid, Prepared>,
    pub heads: Vec<Head>,
}
impl Snapshot {
    pub fn contains(&self, head: &Head) -> bool {
        usize::try_from(head.sequence)
            .ok()
            .and_then(|i| self.heads.get(i))
            == Some(head)
    }
}

impl Coordinator {
    /// This first implementation deliberately verifies a bounded full prefix.
    /// Compacted checkpoints need their own authenticated pending-intent index;
    /// an ordinary backup watermark cannot substitute for that proof.
    pub(super) async fn scan(&self) -> Result<Snapshot> {
        let head = self.ledger.head().await?;
        if head.identity != self.trust.minimum.identity {
            return Err(Error::Integrity);
        }
        if head.sequence < self.trust.minimum.sequence {
            return Err(Error::Rollback);
        }
        if head.sequence > MAX_RECORDS as u64 {
            return Err(Error::Bound);
        }
        let mut current = Head::genesis(head.identity.clone());
        let mut heads = vec![current.clone()];
        let mut prepared: BTreeMap<Uuid, Prepared> = BTreeMap::new();
        let mut jobs = BTreeSet::new();
        let mut pending = None;
        while current.sequence < head.sequence {
            let limit = PAGE_SIZE.min((head.sequence - current.sequence) as usize);
            let page = self.ledger.page(&head, current.sequence, limit).await?;
            if page.is_empty() || page.len() > limit {
                return Err(Error::Integrity);
            }
            for entry in page {
                if let Event::Prepared(intent) = &entry.event {
                    intent.validate().map_err(|_| Error::Integrity)?;
                }
                if entry.previous != current
                    || Entry::next(current.clone(), entry.event.clone())? != entry
                {
                    return Err(Error::Integrity);
                }
                match entry.event {
                    Event::Prepared(intent) => {
                        if pending.is_some()
                            || prepared.contains_key(&intent.request_id)
                            || !jobs.insert(intent.job_id)
                        {
                            return Err(Error::Integrity);
                        }
                        pending = Some(intent.request_id);
                        prepared.insert(
                            intent.request_id,
                            Prepared {
                                intent: *intent,
                                head: entry.head.clone(),
                                committed: None,
                            },
                        );
                    }
                    Event::Committed {
                        request_id,
                        intent_digest,
                    } => {
                        let prior = prepared.get_mut(&request_id).ok_or(Error::Integrity)?;
                        if pending != Some(request_id)
                            || prior.intent.digest() != intent_digest
                            || prior.committed.is_some()
                        {
                            return Err(Error::Integrity);
                        }
                        prior.committed = Some(entry.head.clone());
                        pending = None;
                    }
                }
                current = entry.head;
                heads.push(current.clone());
            }
        }
        let snapshot = Snapshot {
            head,
            prepared,
            heads,
        };
        if current != snapshot.head || !snapshot.contains(&self.trust.minimum) {
            return Err(Error::Integrity);
        }
        if self.ledger.head().await? != snapshot.head {
            return Err(Error::Changed);
        }
        Ok(snapshot)
    }

    pub(super) async fn append(&self, previous: &Head, event: Event) -> Result<Head> {
        if previous.sequence >= MAX_RECORDS as u64 {
            return Err(Error::Bound);
        }
        let expected = Entry::next(previous.clone(), event.clone())?.head;
        let actual = self
            .ledger
            .append(previous, event)
            .await
            .map_err(|_| Error::Ambiguous)?;
        if actual != expected {
            return Err(Error::Ambiguous);
        }
        Ok(actual)
    }
}
