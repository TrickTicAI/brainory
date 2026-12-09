use super::{Error, Result};
use crate::memory::control_plane::cutover_roster;
use memory_protocol::{
    memory::{Fence, Mode},
    Uuid,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub const VERSION: &str = "tricktic.memory.inactive-generation.v1";
pub(super) const MAX_BYTES: usize = 1024 * 1024;
pub(super) const MAX_REVISIONS: i64 = 4096;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Head {
    pub root_id: Uuid,
    pub revision: i64,
    pub publication_id: Uuid,
    pub manifest_sha256: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ImportPin {
    pub identity: cutover_roster::Identity,
    pub roster: cutover_roster::Head,
    pub admission_fence: Fence,
    pub target_snapshot_revision: i64,
    pub source_head: String,
    pub snapshot_id: Uuid,
    pub inventory_sha256: String,
    pub source_snapshot_sha256: Option<String>,
    pub archive_manifest_sha256: String,
    pub native_plan_sha256: BTreeMap<String, String>,
    pub native_families_verified: usize,
    pub preserved_tombstones: usize,
}
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MissingProducer {
    FinalArchiveCensusAndSelectedOutboxes,
    SourceRetirementBarrierAndFinalSnapshot,
    SelectedInstallPinsAndOfflineFencing,
    ExactReleaseCopyRehearsalAndRestore,
}
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub contract: String,
    pub root_id: Uuid,
    pub revision: i64,
    pub publication_id: Uuid,
    pub previous: Option<Head>,
    /// Every publication has a fresh generation. Restoring an older DB never
    /// rewinds custody or mutates memory_recovery_state.restore_id.
    pub restore_generation: Uuid,
    pub imports: BTreeMap<Uuid, ImportPin>,
    pub missing: Vec<MissingProducer>,
}
pub(super) fn missing() -> Vec<MissingProducer> {
    vec![
        MissingProducer::FinalArchiveCensusAndSelectedOutboxes,
        MissingProducer::SourceRetirementBarrierAndFinalSnapshot,
        MissingProducer::SelectedInstallPinsAndOfflineFencing,
        MissingProducer::ExactReleaseCopyRehearsalAndRestore,
    ]
}
pub(super) fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
fn hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
impl Manifest {
    pub fn canonical(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let bytes = serde_json::to_vec(self).map_err(|_| Error::Invalid)?;
        if bytes.len() > MAX_BYTES {
            return Err(Error::Invalid);
        }
        Ok(bytes)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_BYTES {
            return Err(Error::Invalid);
        }
        let value: Self = serde_json::from_slice(bytes).map_err(|_| Error::Invalid)?;
        value.validate()?;
        Ok(value)
    }
    pub fn head(&self) -> Result<Head> {
        Ok(Head {
            root_id: self.root_id,
            revision: self.revision,
            publication_id: self.publication_id,
            manifest_sha256: digest(&self.canonical()?),
        })
    }
    fn validate(&self) -> Result<()> {
        if self.contract != VERSION
            || self.root_id.is_nil()
            || self.publication_id.is_nil()
            || self.restore_generation.is_nil()
            || !(1..=MAX_REVISIONS).contains(&self.revision)
            || self.imports.is_empty()
            || self.imports.len() > 32
            || self.missing != missing()
        {
            return Err(Error::Invalid);
        }
        match (&self.previous, self.revision) {
            (None, 1) => {}
            (Some(p), n)
                if p.root_id == self.root_id
                    && p.revision.checked_add(1) == Some(n)
                    && !p.publication_id.is_nil()
                    && hash(&p.manifest_sha256) => {}
            _ => return Err(Error::Invalid),
        }
        let first = &self.imports.values().next().ok_or(Error::Invalid)?.identity;
        let mut roots = BTreeSet::new();
        for (binding, pin) in &self.imports {
            let id = &pin.identity;
            if *binding != id.binding_id
                || binding.is_nil()
                || pin.snapshot_id.is_nil()
                || id.installation_id != first.installation_id
                || id.authority_id != first.authority_id
                || id.authority_epoch != first.authority_epoch
                || id.tenant_id != first.tenant_id
                || id.origin != first.origin
                || id.installation_id.is_nil()
                || id.authority_id.is_nil()
                || id.tenant_id.is_nil()
                || id.authority_epoch <= 0
                || id.binding_revision <= 0
                || pin.roster.root_id.is_nil()
                || !roots.insert(pin.roster.root_id)
                || pin.roster.revision <= 0
                || pin.roster.publication_id.is_nil()
                || !hash(&pin.roster.manifest_sha256)
                || pin.target_snapshot_revision < 0
                || pin.admission_fence.mode != Mode::Off
                || !pin.admission_fence.paused
                || pin
                    .source_snapshot_sha256
                    .as_ref()
                    .is_some_and(|value| !hash(value))
                || !hash(&pin.inventory_sha256)
                || !hash(&pin.archive_manifest_sha256)
                || pin.source_head.len() != 40
                || !pin.source_head.bytes().all(|b| b.is_ascii_hexdigit())
                || pin.native_plan_sha256.is_empty()
                || pin.native_plan_sha256.len() > 7
                || pin.native_families_verified != pin.native_plan_sha256.len()
                || pin.native_plan_sha256.values().any(|v| !hash(v))
            {
                return Err(Error::Invalid);
            }
        }
        Ok(())
    }
}
