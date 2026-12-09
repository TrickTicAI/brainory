use super::{Error, Result};
use memory_protocol::Uuid;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

pub const VERSION: &str = "tricktic.memory.cutover_roster.v1";
pub(super) const MAX_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub installation_id: Uuid,
    pub authority_id: Uuid,
    pub authority_epoch: i64,
    pub tenant_id: Uuid,
    pub binding_id: Uuid,
    pub binding_revision: i64,
    pub origin: String,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Api,
    Worker,
    Ade,
    NativeHome,
    DirectProducer,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    Active,
    FencedOffline,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Principal {
    DatabaseRole {
        name: String,
    },
    ServiceCredential {
        id: Uuid,
    },
    AgentGrant {
        id: Uuid,
    },
    Client {
        id: Uuid,
        host_id: Uuid,
        daemon_id: Uuid,
        account: String,
        home: String,
    },
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Component {
    pub id: Uuid,
    pub role: Role,
    pub principal: Principal,
    /// Desired disposition is NOT proof of revocation or an active ACK.
    pub desired: Disposition,
    pub implementation_sha256: String,
    pub configuration_sha256: String,
    /// Actual selected owner client paths, e.g. claude_hook, codex_hook, cli, mcp.
    /// No unused customer/export/provider surface is implicitly required.
    pub native_paths: BTreeSet<String>,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Head {
    pub root_id: Uuid,
    pub revision: i64,
    pub manifest_sha256: String,
    pub publication_id: Uuid,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub contract: String,
    pub root_id: Uuid,
    pub identity: Identity,
    pub revision: i64,
    pub publication_id: Uuid,
    pub previous: Option<Head>,
    pub components: Vec<Component>,
}
impl Manifest {
    pub fn canonical(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let mut value = self.clone();
        value.components.sort_by_key(|c| c.id);
        let bytes = serde_json::to_vec(&value).map_err(|_| Error::Invalid)?;
        if bytes.len() > MAX_BYTES {
            return Err(Error::Invalid);
        }
        Ok(bytes)
    }
    pub fn head(&self) -> Result<Head> {
        Ok(Head {
            root_id: self.root_id,
            revision: self.revision,
            manifest_sha256: hex::encode(Sha256::digest(self.canonical()?)),
            publication_id: self.publication_id,
        })
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_BYTES {
            return Err(Error::Invalid);
        }
        let value: Self = serde_json::from_slice(bytes).map_err(|_| Error::Invalid)?;
        value.validate()?;
        Ok(value)
    }
    fn validate(&self) -> Result<()> {
        let i = &self.identity;
        if self.contract != VERSION
            || self.root_id.is_nil()
            || self.publication_id.is_nil()
            || self.revision <= 0
            || self.components.is_empty()
            || self.components.len() > 256
            || [i.installation_id, i.authority_id, i.tenant_id, i.binding_id]
                .iter()
                .any(Uuid::is_nil)
            || i.authority_epoch <= 0
            || i.binding_revision <= 0
        {
            return Err(Error::Invalid);
        }
        let url = reqwest::Url::parse(&i.origin).map_err(|_| Error::Invalid)?;
        if url.path() != "/"
            || url.query().is_some()
            || url.fragment().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
            || !(url.scheme() == "https"
                || url.scheme() == "http"
                    && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
        {
            return Err(Error::Invalid);
        }
        match (&self.previous, self.revision) {
            (None, 1) => {}
            (Some(p), n)
                if p.root_id == self.root_id
                    && p.revision.checked_add(1) == Some(n)
                    && valid_digest(&p.manifest_sha256)
                    && !p.publication_id.is_nil() => {}
            _ => return Err(Error::Invalid),
        }
        let mut ids = BTreeSet::new();
        let mut principals = BTreeSet::new();
        let mut required_roles = BTreeSet::new();
        for c in &self.components {
            if c.id.is_nil()
                || !ids.insert(c.id)
                || !valid_digest(&c.implementation_sha256)
                || !valid_digest(&c.configuration_sha256)
                || c.native_paths.len() > 5
            {
                return Err(Error::Invalid);
            }
            let valid = match (&c.role, &c.principal) {
                (Role::Api | Role::Worker, Principal::DatabaseRole { name }) => {
                    required_roles.insert(if c.role == Role::Api { "api" } else { "worker" });
                    c.desired == Disposition::Active
                        && !name.is_empty()
                        && name.len() <= 63
                        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                }
                (Role::Ade, Principal::ServiceCredential { id }) => {
                    required_roles.insert("ade");
                    c.desired == Disposition::Active && !id.is_nil()
                }
                (
                    Role::NativeHome,
                    Principal::Client {
                        id,
                        host_id,
                        daemon_id,
                        account,
                        home,
                    },
                ) => {
                    !id.is_nil()
                        && !host_id.is_nil()
                        && !daemon_id.is_nil()
                        && !account.is_empty()
                        && account.len() <= 128
                        && home.starts_with('/')
                        && home.len() <= 4096
                        && !home.contains('\0')
                        && !home.split('/').any(|p| p == ".." || p == ".")
                        && !c.native_paths.is_empty()
                }
                (
                    Role::DirectProducer,
                    Principal::ServiceCredential { id } | Principal::AgentGrant { id },
                ) => !id.is_nil(),
                _ => false,
            };
            if !valid
                || c.native_paths.iter().any(|p| {
                    !matches!(
                        p.as_str(),
                        "claude_hook" | "codex_hook" | "muse_hook" | "cli" | "mcp"
                    )
                })
                || c.role != Role::NativeHome && !c.native_paths.is_empty()
            {
                return Err(Error::Invalid);
            }
            let key = match &c.principal {
                Principal::DatabaseRole { name } => format!("db:{:?}:{name}", c.role),
                Principal::ServiceCredential { id } => format!("service:{id}"),
                Principal::AgentGrant { id } => format!("agent:{id}"),
                Principal::Client { id, .. } => format!("client:{id}"),
            };
            if !principals.insert(key) {
                return Err(Error::Invalid);
            }
        }
        if required_roles != BTreeSet::from(["api", "worker", "ade"]) {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}
pub(super) fn valid_digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
#[derive(Debug, Serialize)]
pub struct Receipt {
    pub contract: &'static str,
    pub publication: Head,
    pub current: Head,
    pub desired_components: usize,
    pub projection_verified: bool,
    pub inventory_complete: bool,
    pub production_ready: bool,
}
#[derive(Debug, Serialize)]
pub struct Inspection {
    pub contract: &'static str,
    pub current: Head,
    pub desired_active: usize,
    pub desired_fenced_offline: usize,
    pub projection_verified: bool,
    pub active_acknowledgements_verified: bool,
    pub offline_fencing_verified: bool,
    pub inventory_complete: bool,
    pub production_ready: bool,
}
