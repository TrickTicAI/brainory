use super::{Error, Result};
use memory_protocol::{memory::Fence, Uuid};
use serde::Serialize;
use sha2::{Digest as _, Sha256};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Identity {
    pub ledger: Uuid,
    pub installation: Uuid,
    pub authority: Uuid,
    pub authority_epoch: i64,
    pub tenant: Uuid,
    pub binding: Uuid,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Head {
    pub identity: Identity,
    pub sequence: u64,
    pub digest: [u8; 32],
}
impl Head {
    pub fn genesis(identity: Identity) -> Self {
        let digest = hash(b"tricktic.memory.deletion-ledger.genesis.v1", &identity);
        Self {
            identity,
            sequence: 0,
            digest,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Trust {
    /// Minimum head retained independently of the restorable database. A
    /// deployment must persist later observed minima in that independent trust
    /// system; the coordinator does not silently overwrite its configured pin.
    pub minimum: Head,
}
impl Trust {
    pub(super) fn validate(&self) -> Result<()> {
        let id = &self.minimum.identity;
        if [
            id.ledger,
            id.installation,
            id.authority,
            id.tenant,
            id.binding,
        ]
        .iter()
        .any(Uuid::is_nil)
            || id.authority_epoch <= 0
            || (self.minimum.sequence == 0 && self.minimum != Head::genesis(id.clone()))
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

/// Only opaque identities and admission fences enter the independent log. No
/// content, paths, tokens, plaintext hashes of memory text or arbitrary JSON.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Intent {
    pub request_id: Uuid,
    pub job_id: Uuid,
    pub actor_id: Uuid,
    pub grant_revision: i64,
    pub binding_revision: i64,
    pub preview_id: Uuid,
    pub preview_digest: Uuid,
    pub fence: Fence,
    pub lineages: Vec<Uuid>,
    pub source_incarnations: Vec<Uuid>,
}
impl Intent {
    pub fn digest(&self) -> [u8; 32] {
        hash(b"tricktic.memory.deletion-ledger.intent.v1", self)
    }
    pub(super) fn validate(&self) -> Result<()> {
        if [
            self.request_id,
            self.job_id,
            self.actor_id,
            self.preview_id,
            self.preview_digest,
        ]
        .iter()
        .any(Uuid::is_nil)
            || self.grant_revision <= 0
            || self.binding_revision <= 0
            || self.fence.permission_revision <= 0
            || self.fence.deletion_watermark < 0
            || self.fence.policy_epochs.is_empty()
            || self.fence.policy_epochs.len() > 16
            || self.fence.policy_epochs.iter().any(|v| *v <= 0)
            || self.lineages.len() + self.source_incarnations.len() == 0
            || [&self.lineages, &self.source_incarnations]
                .iter()
                .any(|ids| {
                    ids.len() > 256
                        || ids.iter().any(Uuid::is_nil)
                        || ids.windows(2).any(|pair| pair[0] >= pair[1])
                })
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum Event {
    Prepared(Box<Intent>),
    Committed {
        request_id: Uuid,
        intent_digest: [u8; 32],
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub previous: Head,
    pub event: Event,
    pub head: Head,
}
impl Entry {
    pub fn next(previous: Head, event: Event) -> Result<Self> {
        let sequence = previous.sequence.checked_add(1).ok_or(Error::Bound)?;
        let digest = hash(
            b"tricktic.memory.deletion-ledger.entry.v1",
            &(&previous, &event),
        );
        let head = Head {
            identity: previous.identity.clone(),
            sequence,
            digest,
        };
        Ok(Self {
            previous,
            event,
            head,
        })
    }
}

fn hash<T: Serialize>(domain: &[u8], value: &T) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(domain);
    digest.update([0]);
    // These concrete DTOs contain only primitive values and ordered vectors;
    // serialization cannot fail or depend on map iteration/Unicode escaping.
    digest.update(serde_json::to_vec(value).expect("ledger primitives serialize"));
    digest.finalize().into()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalReceipt {
    pub request_id: Uuid,
    pub job_id: Uuid,
    pub intent_digest: [u8; 32],
    pub prepared: Head,
}
impl LocalReceipt {
    pub(super) fn matches(&self, intent: &Intent, prepared: &Head) -> bool {
        self.request_id == intent.request_id
            && self.job_id == intent.job_id
            && self.intent_digest == intent.digest()
            && self.prepared == *prepared
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Context {
    pub restore_id: Uuid,
    pub identity: Identity,
    pub fence: Fence,
    pub inventory_revision: u64,
    pub required_families: Vec<String>,
    pub barrier_closed: bool,
    pub applied: Head,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Disposition {
    Verified,
    /// The family adapter proved there are no selected owned copies; this must
    /// not be inferred from an empty registration or missing inventory.
    NoSelectedOwnedCopies,
    Pending,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Closure {
    pub family: String,
    pub context: Context,
    pub head: Head,
    pub disposition: Disposition,
}

/// An observation from an inactive rehearsal/coordinator. Not a production
/// activation ticket; there is deliberately no method to open serving.
#[derive(Debug, PartialEq, Eq)]
pub struct Report {
    pub checked_head: Head,
    pub restore_id: Uuid,
    pub inventory_revision: u64,
    pub verified_families: usize,
    pub barrier_remains_closed: bool,
}

pub const REQUIRED_FAMILIES: &[&str] = &[
    "D1.items_versions_sources",
    "D1.retrieval_derived",
    "D2.candidates_reviews_approvals",
    "D3.capture",
    "D3.documents",
    "D3.local_sync",
    "D3.consolidation_reflection",
    "D4.graph",
    "D5.references",
    "D5.context",
    "D6.operational",
    "D7.quality",
    "D8.clients_grants",
    "D9.jobs",
    "D10.providers",
    "D10.embeddings",
    "D10.rerank",
    "D11.recovery_exports",
    "D12.external_references",
    "managed_copies",
];
