//! D8 enrollment. Authentication and home attestation are independent of UI
//! selection; only explicit owned-authority fixtures select this backend.
use crate::memory::store::items::{Error, ItemStore, Result};
use memory_protocol::{
    memory::{Fence, Scope},
    memory_client::*,
    Uuid,
};
use serde_json::{json, Value};
use sqlx::Row;
use time::OffsetDateTime;

pub(in crate::memory) mod admitted;
mod admitted_io;
mod bootstrap;
mod commands;
mod credentials;
pub mod family;
mod http;
mod probes;
pub(in crate::memory) mod recall_policy;
mod receipts;
mod reports;
#[cfg(test)]
pub(in crate::memory) mod tests;
pub mod workspaces;

#[derive(Clone)]
pub struct Fleet {
    pub store: ItemStore,
}

/// Produced by the enrolled-host adapter after verifying user/project/daemon
/// membership. This seam is deliberately absent from browser dispatch routes.
pub struct AttestedHome {
    pub host: Uuid,
    pub daemon: Uuid,
    pub home: Home,
    pub authority_origin: String,
}
impl Fleet {
    pub fn new(store: ItemStore) -> Self {
        Self { store }
    }
    pub async fn enroll(&self, s: &Scope, f: &Fence, h: AttestedHome) -> Result<Uuid> {
        admitted::validate_home(s, &h)?;
        let mut a = self
            .store
            .access(s, f, "memory.manage_clients", true)
            .await?;
        let id = admitted::enroll(&mut a, h).await?;
        a.commit().await?;
        Ok(id)
    }
}

fn action_name(action: Action) -> &'static str {
    match action {
        Action::Install => "install",
        Action::Repair => "repair",
        Action::Refresh => "refresh",
        Action::Rotate => "rotate",
        Action::Revoke => "revoke",
    }
}
