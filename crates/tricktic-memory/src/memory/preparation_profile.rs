//! Operator-owned process configuration for closed metadata preparation only.
//! No request handler accepts this format; no ordinary read/write or worker
//! admission can be obtained from loading it.
use super::{
    control_plane::cutover_roster::{runtime::RuntimePin, Error, Head, Identity, Result, Root},
    runtime_authority::{ClosedPreparation, RuntimeAuthority},
};
use memory_protocol::Uuid;
use serde::Deserialize;
use sqlx::PgPool;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

pub const VERSION: &str = "tricktic.memory.closed_preparation.v1";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    contract: String,
    bindings: Vec<Binding>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    roster_root: PathBuf,
    identity: Identity,
    head: Head,
    api_component_id: Uuid,
    service_component_id: Uuid,
    implementation_sha256: String,
    configuration_sha256: String,
}

/// `operator_uid` and `path` come from trusted process configuration, never
/// from a bearer request. Files and their ancestors are checked using roster
/// custody rules. A changed root/head fails startup and every later admission.
pub fn load(pool: PgPool, path: &Path, operator_uid: u32) -> Result<RuntimeAuthority> {
    let bytes = Root::read_operator_configuration(path, operator_uid)?;
    let profile: Profile = serde_json::from_slice(&bytes).map_err(|_| Error::Invalid)?;
    if profile.contract != VERSION || profile.bindings.is_empty() || profile.bindings.len() > 32 {
        return Err(Error::Invalid);
    }
    let mut bindings = Vec::with_capacity(profile.bindings.len());
    for b in profile.bindings {
        if b.api_component_id.is_nil()
            || b.service_component_id.is_nil()
            || !digest(&b.implementation_sha256)
            || !digest(&b.configuration_sha256)
        {
            return Err(Error::Invalid);
        }
        let root = Arc::new(Root::open(&b.roster_root, operator_uid, b.head.root_id)?);
        // Verify the actual independent artifact, not just a configuration
        // claiming that an expected head exists. SQL/runtime role and grant
        // checks still occur within each admitted transaction.
        drop(RuntimePin::acquire(&root, &b.identity, &b.head)?);
        bindings.push(ClosedPreparation {
            root,
            identity: b.identity,
            head: b.head,
            api_component_id: b.api_component_id,
            service_component_id: b.service_component_id,
            implementation_sha256: b.implementation_sha256,
            configuration_sha256: b.configuration_sha256,
        });
    }
    RuntimeAuthority::closed_preparation_set(pool, bindings)
}

fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(test)]
mod tests;
