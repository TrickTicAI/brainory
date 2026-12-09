use super::{Error, Head, Manifest, Result};
pub(super) use crate::memory::control_plane::protected_root::Lock;
pub use crate::memory::control_plane::protected_root::Root;
use std::path::Path;
impl Root {
    /// Read an operator-owned bounded input without following any path component.
    pub fn read_manifest(&self, path: &Path) -> Result<Manifest> {
        Manifest::decode(&Self::read_operator_configuration(path, self.operator_uid)?)
    }
}
impl Lock {
    pub(super) fn head(&self) -> Result<Option<Head>> {
        self.recheck_path()?;
        if !self.root.exists("head.json")? {
            // Only an interrupted first publication can start without a head.
            // Never infer revision one after a later publication lost its pin.
            if self.root.exists("revision-00000000000000000002.json")? {
                return Err(Error::Changed);
            }
            return Ok(None);
        }
        let head: Head =
            serde_json::from_slice(&self.root.read("head.json")?).map_err(|_| Error::Changed)?;
        if head.root_id != self.root.id
            || head.revision <= 0
            || head.publication_id.is_nil()
            || !super::types::valid_digest(&head.manifest_sha256)
        {
            return Err(Error::Changed);
        }
        Ok(Some(head))
    }
    pub(super) fn manifest(&self, head: &Head) -> Result<Manifest> {
        self.recheck_path()?;
        let value = Manifest::decode(
            &self
                .root
                .read(&format!("revision-{:020}.json", head.revision))?,
        )?;
        if &value.head()? != head || head.root_id != self.root.id {
            return Err(Error::Changed);
        }
        Ok(value)
    }
    pub(super) fn advance(&self, manifest: &Manifest) -> Result<Head> {
        if !self.writer {
            return Err(Error::Denied);
        }
        let head = manifest.head()?;
        if head.root_id != self.root.id {
            return Err(Error::Changed);
        }
        let current = self.head()?;
        if current.as_ref() == Some(&head) {
            if self.manifest(&head)?.canonical()? != manifest.canonical()? {
                return Err(Error::Changed);
            }
            return Ok(head);
        }
        if current != manifest.previous {
            return Err(Error::Changed);
        }
        if let Some(previous) = &current {
            // A malformed or replaced previous artifact cannot be used as a
            // trusted predecessor merely because its head file still exists.
            if self.manifest(previous)?.identity != manifest.identity {
                return Err(Error::Changed);
            }
        }
        let name = format!("revision-{:020}.json", head.revision);
        let bytes = manifest.canonical()?;
        if self.root.exists(&name)? {
            // Crash after immutable artifact publication but before head CAS.
            if self.root.read(&name)? != bytes {
                return Err(Error::Changed);
            }
        } else {
            self.root.replace(&name, &bytes, true)?;
        }
        self.root.replace(
            "head.json",
            &serde_json::to_vec(&head).map_err(|_| Error::Invalid)?,
            false,
        )?;
        Ok(head)
    }
}
