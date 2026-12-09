//! Restrictive controls for the explicitly selected owned store.
//!
//! This is not an activation authority. It can stop or restrict an already
//! provisioned binding, but cannot enable learning, resume a pause, certify a
//! host inventory, or satisfy the independent deletion-ledger restore barrier.
use crate::memory::store::items::{Error, ItemStore, Result};
use memory_protocol::memory::{ActorKind, Coverage, Fence, Mode, Scope};
use memory_protocol::Uuid;
use serde::{Deserialize, Serialize};

pub mod cutover_generation;
pub mod cutover_roster;
pub mod expected_inventory;
mod inventory;
mod policy;
mod protected_root;
#[cfg(test)]
mod tests;

pub const VERSION: &str = "tricktic.memory.restrictive_controls.v1";

#[derive(Clone)]
pub struct Controls {
    store: ItemStore,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Restriction {
    pub mode: Mode,
    pub paused: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub contract: String,
    pub request_id: Uuid,
    pub admission_fence: Fence,
    pub resulting_fence: Fence,
}

/// This observed set is explicitly not the complete fleet inventory. A missing
/// host cannot be proven absent by querying the target's currently known rows.
#[derive(Clone, Debug, Serialize)]
pub struct Inspection {
    pub contract: String,
    pub fence: Fence,
    pub known_source_count: i64,
    pub active_client_count: i64,
    pub sources: Vec<Coverage>,
    pub truncated: bool,
    pub inventory_complete: bool,
    pub activation_blockers: Vec<&'static str>,
}

impl Controls {
    pub fn new(store: ItemStore) -> Self {
        Self { store }
    }
}

fn owner(scope: &Scope) -> Result<()> {
    if scope.actor_kind != ActorKind::Owner {
        return Err(Error::Denied);
    }
    Ok(())
}
