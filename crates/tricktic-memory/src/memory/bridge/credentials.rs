//! Only a UUID reference is persisted. No secret is accepted from the browser.
use super::error::Failure;
use memory_protocol::Uuid;
use std::{
    fs::OpenOptions,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

pub(super) struct Material(pub String);
impl Drop for Material {
    fn drop(&mut self) {
        // Best effort; reqwest owns a separate bounded header copy.
        let bytes = std::mem::take(&mut self.0).into_bytes();
        let mut bytes = bytes;
        bytes.fill(0);
    }
}
pub(super) fn load(root: &Path, id: Uuid) -> Result<Material, Failure> {
    let meta = std::fs::symlink_metadata(root).map_err(|_| Failure::unavailable())?;
    // SAFETY: geteuid takes no arguments and has no preconditions.
    let uid = unsafe { libc::geteuid() };
    if !meta.is_dir() || meta.mode() & 0o077 != 0 || meta.uid() != uid {
        return Err(Failure::unavailable());
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(root.join(id.to_string()))
        .map_err(|_| Failure::unavailable())?;
    let meta = file.metadata().map_err(|_| Failure::unavailable())?;
    if !meta.is_file()
        || meta.mode() & 0o077 != 0
        || meta.uid() != uid
        || !(32..=4096).contains(&meta.len())
    {
        return Err(Failure::unavailable());
    }
    let mut material = String::new();
    file.read_to_string(&mut material)
        .map_err(|_| Failure::unavailable())?;
    if material.len() > 4096 || !material.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(Failure::unavailable());
    }
    Ok(Material(material))
}
