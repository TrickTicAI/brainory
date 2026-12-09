//! Filesystem leases bridge database commit, queueing and process launch.
use super::*;
use memory_protocol::memory::settings::CliStorage;
use std::{
    fs,
    os::{
        fd::AsRawFd,
        unix::fs::{OpenOptionsExt, PermissionsExt},
    },
    path::Path,
};

#[derive(Clone, Debug)]
pub struct Executable {
    path: PathBuf,
    // A separate open file description per selection; clones share its lifetime.
    _lease: Option<Arc<fs::File>>,
}
impl Executable {
    pub fn external(path: PathBuf) -> Self {
        Self { path, _lease: None }
    }
    pub(super) fn managed(path: PathBuf, directory: &Path) -> Result<Self> {
        let lease = lock(directory, libc::LOCK_SH | libc::LOCK_NB)?;
        Ok(Self {
            path,
            _lease: Some(Arc::new(lease)),
        })
    }
}
impl std::ops::Deref for Executable {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf {
        &self.path
    }
}
impl AsRef<std::ffi::OsStr> for Executable {
    fn as_ref(&self) -> &std::ffi::OsStr {
        self.path.as_os_str()
    }
}
impl AsRef<Path> for Executable {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}
impl PartialEq for Executable {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path
    }
}
impl Eq for Executable {}

pub(super) fn lock(path: &Path, mode: i32) -> Result<fs::File> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(path)?;
    if unsafe { libc::flock(file.as_raw_fd(), mode) } != 0 {
        return Err(Error::Storage);
    }
    Ok(file)
}
impl Manager {
    pub(super) fn tool_root(&self, tenant: Uuid, tool: Tool) -> Result<PathBuf> {
        self.ensure_storage()?;
        let account = self.root.join(tenant.to_string());
        package::private_dir(&account)?;
        let root = account.join(tool.key());
        package::private_dir(&root)?;
        Ok(root)
    }
    pub(super) async fn operation(&self, tenant: Uuid, tool: Tool) -> Result<fs::File> {
        let root = self.tool_root(tenant, tool)?;
        // Never block a Tokio worker while another process holds cleanup's lock.
        tokio::task::spawn_blocking(move || lock(&root, libc::LOCK_SH))
            .await
            .map_err(|_| Error::Storage)?
    }
    pub(super) async fn cleanup(&self, tenant: Uuid, tool: Tool) -> Result<()> {
        self.cleanup_with_proc(tenant, tool, Path::new("/proc"))
            .await
    }
    pub(super) async fn cleanup_with_proc(
        &self,
        tenant: Uuid,
        tool: Tool,
        proc_root: &Path,
    ) -> Result<()> {
        // A caller can be cancelled while a blocking collector is deleting.
        // Keep the transaction and filesystem lock in an independently owned
        // task until deletion and publication finish; dropping its join handle
        // does not cancel it.
        let manager = self.clone();
        let proc_root = proc_root.to_owned();
        tokio::spawn(async move { manager.cleanup_inner(tenant, tool, &proc_root).await })
            .await
            .map_err(|_| Error::Storage)?
    }
    async fn cleanup_inner(&self, tenant: Uuid, tool: Tool, proc_root: &Path) -> Result<()> {
        let root = self.tool_root(tenant, tool)?;
        // A check, selection or staging operation still owns uncommitted state.
        // Retry on the next scheduler tick instead of waiting behind model work.
        let Ok(_operation) = lock(&root, libc::LOCK_EX | libc::LOCK_NB) else {
            return Ok(());
        };
        let operation = Arc::new(_operation);
        let mut tx = self.pool.begin().await?;
        // Includes owner policy transactions, which don't take filesystem leases.
        let mut state = Self::state(&mut tx, tenant, tool, true).await?;
        let protected = [&state.active, &state.pending, &state.previous]
            .into_iter()
            .flatten()
            .map(|p| p.directory.clone())
            .collect::<Vec<_>>();
        let proc_root = proc_root.to_owned();
        let collector_lease = operation.clone();
        state.storage = Some(
            tokio::task::spawn_blocking(move || {
                // Also survive runtime shutdown dropping the async owner.
                let _operation = collector_lease;
                collect(&root, &protected, &proc_root)
            })
            .await
            .map_err(|_| Error::Storage)??,
        );
        Self::save(&mut tx, tenant, tool, &state).await?;
        tx.commit().await?;
        Ok(())
    }
}

/// Fail closed on an unreadable process, descriptor table, or namespace. A
/// vanished process/descriptor is harmless; permission failures are not.
fn process_paths(proc_root: &Path) -> std::io::Result<Vec<PathBuf>> {
    fn links(task: &Path, paths: &mut Vec<PathBuf>) -> std::io::Result<()> {
        for name in ["exe", "cwd"] {
            match fs::read_link(task.join(name)) {
                Ok(path) => paths.push(path),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        let fds = match fs::read_dir(task.join("fd")) {
            Ok(fds) => fds,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        for fd in fds {
            match fs::read_link(fd?.path()) {
                Ok(path) => paths.push(path),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
    let mut paths = Vec::new();
    for process in fs::read_dir(proc_root)? {
        let process = process?;
        if !process
            .file_name()
            .to_string_lossy()
            .bytes()
            .all(|b| b.is_ascii_digit())
        {
            continue;
        }
        let tasks = match fs::read_dir(process.path().join("task")) {
            Ok(tasks) => tasks,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        for task in tasks {
            links(&task?.path(), &mut paths)?;
        }
    }
    Ok(paths)
}
fn bytes(path: &Path) -> Result<u64> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_symlink() {
        return Err(Error::Integrity);
    }
    if meta.is_file() {
        return Ok(meta.len());
    }
    if !meta.is_dir() {
        return Err(Error::Integrity);
    }
    fs::read_dir(path)?.try_fold(0u64, |sum, entry| {
        sum.checked_add(bytes(&entry?.path())?).ok_or(Error::Limit)
    })
}
fn writable(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() {
        return Err(Error::Integrity);
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            writable(&entry.path())?;
        }
    }
    Ok(())
}
pub(super) fn collect(root: &Path, protected: &[PathBuf], proc_root: &Path) -> Result<CliStorage> {
    let mut stats = CliStorage::default();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let path = entry.path();
        let size = bytes(&path)?;
        // Scan immediately before deletion. Managed launches are fenced by the
        // root lock and per-package leases, including the pre-spawn queue gap.
        let processes = process_paths(proc_root);
        let in_use = processes
            .as_ref()
            .map_or(true, |paths| paths.iter().any(|p| p.starts_with(&path)));
        let lease = if !protected.contains(&path) && !in_use {
            lock(&path, libc::LOCK_EX | libc::LOCK_NB).ok()
        } else {
            None
        };
        if let Some(_lease) = lease {
            writable(&path)?;
            fs::remove_dir_all(&path)?;
            let manifest = root.join(format!(".{}.json", entry.file_name().to_string_lossy()));
            match fs::remove_file(manifest) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            stats.removed_packages += 1;
            stats.removed_bytes += size;
        } else {
            stats.deferred |= !protected.contains(&path);
            stats.retained_packages += 1;
            stats.retained_bytes += size;
        }
    }
    Ok(stats)
}
