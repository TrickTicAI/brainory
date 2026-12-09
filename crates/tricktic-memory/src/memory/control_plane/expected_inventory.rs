//! Prerequisite verifier, not an exhaustive inventory producer or activation.
//!
//! There is deliberately no production implementation of the sealed source
//! trait. Its private, non-deserializable snapshot cannot originate from a
//! browser list or a service bearer alone. A future source must independently
//! verify complete membership and authenticated component acknowledgements.
use memory_protocol::memory::{Fence, Scope};
use memory_protocol::Uuid;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub const VERSION: &str = "tricktic.memory.expected_inventory_prerequisite.v1";
const MAX_COMPONENTS: usize = 4096;
const ACK_SECONDS: i64 = 60;

mod sealed {
    pub trait Sealed {}
}

/// Implementations belong to a separately qualified server trust adapter. The
/// only implementation today is a deterministic unit-test fixture. Returning a
/// cached list without current revocation/membership/config checks is forbidden.
pub trait TrustedInventorySource: sealed::Sealed {
    fn current(&self) -> Result<TrustedSnapshot, Unavailable>;
}

/// Exact trusted input expected by the caller after scope/fence admission.
/// It contains no component list and grants no authority on its own.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Pin {
    pub scope: Scope,
    pub fence: Fence,
    pub inventory_revision: u64,
    pub configuration_revision: u64,
    pub membership_revision: u64,
    pub trust_root_id: Uuid,
    pub trust_root_revision: u64,
    pub source_receipt_sha256: String,
    pub inventory_sha256: String,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub enum Role {
    Api,
    Worker,
    Ade,
    Hook,
    Cli,
    Mcp,
    LocalCopy,
    Provider,
    DirectProducer,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
struct Component {
    id: Uuid,
    role: Role,
    /// Trusted adapter's authenticated component principal, never the owner
    /// Scope relabeled as an agent. Bind host/daemon/account identity there.
    principal_id: Uuid,
    principal_revision: u64,
    security_generation: u64,
    installation_generation: u64,
    configuration_sha256: String,
    implementation_sha256: String,
    required_contracts: BTreeSet<String>,
}

#[derive(Clone)]
struct Member {
    component: Component,
    connected: bool,
    revoked: bool,
    connection_revision: u64,
}

#[derive(Clone)]
struct Acknowledgement {
    component: Component,
    pin: Pin,
    connection_revision: u64,
    observed_at: i64,
    expires_at: i64,
    enforced_contracts: BTreeSet<String>,
    enforcement_receipt_sha256: String,
}

/// No Deserialize, public fields or production constructor. This object is a
/// trust-adapter result; a digest alone cannot turn submitted JSON into one.
#[derive(Clone)]
pub struct TrustedSnapshot {
    pin: Pin,
    checked_at: i64,
    expires_at: i64,
    source_revoked: bool,
    expected: Vec<Component>,
    current_members: Vec<Member>,
    acknowledgements: Vec<Acknowledgement>,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("Expected memory inventory prerequisite is unavailable.")]
pub struct Unavailable;

#[derive(Debug, Serialize)]
pub struct Evidence {
    pub contract_version: &'static str,
    pub inventory_sha256: String,
    pub verified_components: usize,
    pub expires_at: i64,
    pub expected_acknowledgements_current: bool,
    pub inventory_complete: bool,
    pub production_ready: bool,
}

fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn fresh(observed: i64, expiry: i64, now: i64) -> bool {
    observed <= now
        && observed
            .checked_add(ACK_SECONDS)
            .is_some_and(|limit| expiry <= limit && now < expiry && now < limit)
}

fn seal(pin: &Pin, expected: &[Component]) -> Result<String, Unavailable> {
    // Versioned deterministic framing. Inventory digest is excluded from its
    // own input; all authority/configuration/receipt pins and component identity
    // are included. BTreeMap fixes component order and detects duplicates.
    let components: BTreeMap<_, _> = expected.iter().map(|c| (c.id, c)).collect();
    if components.len() != expected.len() {
        return Err(Unavailable);
    }
    let value = serde_json::json!({
        "contract": VERSION, "scope": pin.scope, "fence": pin.fence,
        "inventory_revision": pin.inventory_revision,
        "configuration_revision": pin.configuration_revision,
        "membership_revision": pin.membership_revision,
        "trust_root_id": pin.trust_root_id,
        "trust_root_revision": pin.trust_root_revision,
        "source_receipt_sha256": pin.source_receipt_sha256,
        "components": components,
    });
    Ok(hex::encode(Sha256::digest(
        serde_json::to_vec(&value).map_err(|_| Unavailable)?,
    )))
}

/// Checks only the stated prerequisite. Caller supplies trusted server time,
/// never a browser timestamp. Success never widens facade controls/coverage.
pub fn verify(
    source: &impl TrustedInventorySource,
    expected_pin: &Pin,
    now: i64,
) -> Result<Evidence, Unavailable> {
    let snapshot = source.current()?;
    if &snapshot.pin != expected_pin
        || snapshot.source_revoked
        || !fresh(snapshot.checked_at, snapshot.expires_at, now)
        || snapshot.expected.is_empty()
        || snapshot.expected.len() > MAX_COMPONENTS
        || snapshot.pin.inventory_revision == 0
        || snapshot.pin.configuration_revision == 0
        || snapshot.pin.membership_revision == 0
        || snapshot.pin.trust_root_revision == 0
        || snapshot.pin.trust_root_id.is_nil()
        || snapshot.pin.scope.tenant_id.is_nil()
        || snapshot.pin.scope.authority_id.is_nil()
        || snapshot.pin.scope.installation_id.is_nil()
        || snapshot.pin.scope.binding_id.is_nil()
        || snapshot.pin.scope.actor_id.is_nil()
        || snapshot.pin.scope.authority_epoch <= 0
        || snapshot.pin.scope.binding_revision <= 0
        || snapshot.pin.scope.grant_revision <= 0
        || snapshot.pin.fence.policy_epochs.is_empty()
        || snapshot
            .pin
            .fence
            .policy_epochs
            .iter()
            .any(|epoch| *epoch < 0)
        || !digest(&snapshot.pin.source_receipt_sha256)
        || !digest(&snapshot.pin.inventory_sha256)
        || seal(&snapshot.pin, &snapshot.expected)? != snapshot.pin.inventory_sha256
        || snapshot.current_members.len() != snapshot.expected.len()
        || snapshot.acknowledgements.len() != snapshot.expected.len()
    {
        return Err(Unavailable);
    }
    let members: BTreeMap<_, _> = snapshot
        .current_members
        .iter()
        .map(|m| (m.component.id, m))
        .collect();
    let acknowledgements: BTreeMap<_, _> = snapshot
        .acknowledgements
        .iter()
        .map(|a| (a.component.id, a))
        .collect();
    if members.len() != snapshot.expected.len() || acknowledgements.len() != snapshot.expected.len()
    {
        return Err(Unavailable);
    }
    let mut expires_at = snapshot.expires_at;
    for component in &snapshot.expected {
        let member = members.get(&component.id).ok_or(Unavailable)?;
        let ack = acknowledgements.get(&component.id).ok_or(Unavailable)?;
        if component.id.is_nil()
            || component.principal_id.is_nil()
            || component.principal_revision == 0
            || component.security_generation == 0
            || component.installation_generation == 0
            || !digest(&component.configuration_sha256)
            || !digest(&component.implementation_sha256)
            || component.required_contracts.is_empty()
            || component.required_contracts.len() > 32
            || component
                .required_contracts
                .iter()
                .any(|c| c.is_empty() || c.len() > 128)
            || &member.component != component
            || &ack.component != component
            || !member.connected
            || member.revoked
            || member.connection_revision == 0
            || ack.connection_revision != member.connection_revision
            || ack.pin != snapshot.pin
            || !fresh(ack.observed_at, ack.expires_at, now)
            || !digest(&ack.enforcement_receipt_sha256)
            || !component
                .required_contracts
                .is_subset(&ack.enforced_contracts)
        {
            return Err(Unavailable);
        }
        expires_at = expires_at.min(ack.expires_at);
    }
    Ok(Evidence {
        contract_version: VERSION,
        inventory_sha256: snapshot.pin.inventory_sha256,
        verified_components: snapshot.expected.len(),
        expires_at,
        expected_acknowledgements_current: true,
        inventory_complete: false,
        production_ready: false,
    })
}

#[cfg(test)]
mod tests;
