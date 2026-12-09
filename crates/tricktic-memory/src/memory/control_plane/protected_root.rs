use super::cutover_roster::{Error, Result};
const MAX_BYTES: usize = 1024 * 1024;
use memory_protocol::Uuid;
use std::{
    ffi::CString,
    fs::File,
    io::{Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{MetadataExt, PermissionsExt},
    },
    path::{Component, Path, PathBuf},
};

/// Trusted process configuration, never a caller-selected request path. Operator
/// ownership authenticates files; digests only bind their exact content. The
/// directory must be retained independently from restorable database snapshots.
pub struct Root {
    directory: File,
    path: PathBuf,
    pub(super) operator_uid: u32,
    pub(super) id: Uuid,
}
pub(super) struct Lock {
    pub(super) root: Root,
    file: File,
    pub(super) writer: bool,
}
impl Drop for Lock {
    fn drop(&mut self) {
        // SAFETY: file owns a valid descriptor for the lifetime of this lock.
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}
fn open_at(directory: &File, name: &str, flags: i32, mode: libc::mode_t) -> Result<File> {
    let name = CString::new(name).map_err(|_| Error::Invalid)?;
    // SAFETY: name is NUL terminated and directory owns a valid descriptor.
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK,
            mode,
        )
    };
    if fd < 0 {
        return Err(Error::Unavailable);
    }
    // SAFETY: openat returned a new owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}
fn directory(path: &Path, operator_uid: u32) -> Result<File> {
    if !path.is_absolute() {
        return Err(Error::Invalid);
    }
    let mut current = File::open("/")?;
    let parts: Vec<_> = path.components().collect();
    if parts.len() < 2 {
        return Err(Error::Invalid);
    }
    for (index, component) in parts.iter().enumerate().skip(1) {
        let Component::Normal(name) = component else {
            return Err(Error::Invalid);
        };
        let name = name.to_str().ok_or(Error::Invalid)?;
        current = open_at(&current, name, libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
        let meta = current.metadata()?;
        let last = index == parts.len() - 1;
        // Sticky root-owned temporary ancestors are safe for owner-created test
        // roots. A writable non-sticky ancestor can replace the root and fails.
        let trusted_owner = meta.uid() == 0 || meta.uid() == operator_uid;
        let protected =
            meta.mode() & 0o022 == 0 || meta.uid() == 0 && meta.mode() & libc::S_ISVTX != 0;
        if !meta.is_dir()
            || !trusted_owner
            || !protected
            || last && (meta.uid() != operator_uid || meta.mode() & 0o027 != 0)
        {
            return Err(Error::Denied);
        }
    }
    Ok(current)
}
fn checked_file(
    directory: &File,
    operator_uid: u32,
    name: &str,
    flags: i32,
    limit: usize,
) -> Result<File> {
    let file = open_at(directory, name, flags, 0o640)?;
    let m = file.metadata()?;
    if !m.is_file()
        || m.nlink() != 1
        || m.uid() != operator_uid
        || m.gid() != directory.metadata()?.gid()
        || m.mode() & 0o027 != 0
        || m.len() > limit as u64
    {
        return Err(Error::Denied);
    }
    Ok(file)
}
impl Root {
    /// Opens an existing operator-created directory. No automatic initialization
    /// or directory creation under an application/runtime account.
    pub fn open(path: &Path, operator_uid: u32, root_id: Uuid) -> Result<Self> {
        if root_id.is_nil() {
            return Err(Error::Invalid);
        }
        Ok(Self {
            directory: directory(path, operator_uid)?,
            path: path.to_owned(),
            operator_uid,
            id: root_id,
        })
    }
    /// Require the independently configured publisher OS identity without
    /// taking a publication lock or modifying artifacts.
    pub(in crate::memory) fn require_operator(&self) -> Result<()> {
        self.recheck_path()?;
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } != self.operator_uid {
            return Err(Error::Denied);
        }
        Ok(())
    }
    /// Read bounded trusted process configuration with the same custody rules
    /// as roster artifacts. This is not a request-path or HTTP file reader.
    pub fn read_operator_configuration(path: &Path, operator_uid: u32) -> Result<Vec<u8>> {
        Self::read_operator_input(path, operator_uid, MAX_BYTES)
    }
    /// Native import manifests keep their existing fixed 16 MiB bound. Roster
    /// and executable configuration reads retain their smaller 1 MiB bound.
    pub fn read_operator_import_input(path: &Path, operator_uid: u32) -> Result<Vec<u8>> {
        Self::read_operator_input(path, operator_uid, 16 * 1024 * 1024)
    }
    fn read_operator_input(path: &Path, operator_uid: u32, limit: usize) -> Result<Vec<u8>> {
        let parent = path.parent().ok_or(Error::Invalid)?;
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or(Error::Invalid)?;
        let dir = directory(parent, operator_uid)?;
        let mut bytes = Vec::new();
        checked_file(&dir, operator_uid, name, libc::O_RDONLY, limit)?
            .take((limit + 1) as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() > limit {
            return Err(Error::Invalid);
        }
        // Reject a replaced parent even though the original descriptor survived.
        let now = directory(parent, operator_uid)?;
        let before = dir.metadata()?;
        let after = now.metadata()?;
        if (before.dev(), before.ino()) != (after.dev(), after.ino()) {
            return Err(Error::Changed);
        }
        Ok(bytes)
    }
    pub(super) fn lock(&self, writer: bool) -> Result<Lock> {
        self.recheck_path()?;
        // SAFETY: geteuid takes no arguments and has no preconditions.
        if writer && unsafe { libc::geteuid() } != self.operator_uid {
            return Err(Error::Denied);
        }
        let file = self.open_file(
            "lock",
            if writer {
                libc::O_RDWR | libc::O_CREAT
            } else {
                libc::O_RDONLY
            },
        )?;
        // SAFETY: file owns a valid descriptor, operation is a flock constant.
        if unsafe {
            libc::flock(
                file.as_raw_fd(),
                (if writer { libc::LOCK_EX } else { libc::LOCK_SH }) | libc::LOCK_NB,
            )
        } != 0
        {
            return Err(Error::Unavailable);
        }
        if writer {
            // Preserve the explicit operator-write/runtime-group-read contract,
            // independent of the invoking shell's umask.
            file.set_permissions(std::fs::Permissions::from_mode(0o640))?;
            file.sync_all()?;
            self.directory.sync_all()?;
        }
        Ok(Lock {
            root: Root {
                directory: self.directory.try_clone()?,
                path: self.path.clone(),
                operator_uid: self.operator_uid,
                id: self.id,
            },
            file,
            writer,
        })
    }
    fn recheck_path(&self) -> Result<()> {
        let current = directory(&self.path, self.operator_uid)?;
        let expected = self.directory.metadata()?;
        let actual = current.metadata()?;
        if (expected.dev(), expected.ino()) != (actual.dev(), actual.ino()) {
            return Err(Error::Changed);
        }
        Ok(())
    }
    fn open_file(&self, name: &str, flags: i32) -> Result<File> {
        checked_file(&self.directory, self.operator_uid, name, flags, MAX_BYTES)
    }

    pub(super) fn read(&self, name: &str) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.open_file(name, libc::O_RDONLY)?
            .take((MAX_BYTES + 1) as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_BYTES {
            return Err(Error::Invalid);
        }
        Ok(bytes)
    }
    pub(super) fn exists(&self, name: &str) -> Result<bool> {
        let name = CString::new(name).map_err(|_| Error::Invalid)?;
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: pointers are valid and fstatat initializes stat on success.
        let result = unsafe {
            libc::fstatat(
                self.directory.as_raw_fd(),
                name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if result == 0 {
            return Ok(true);
        }
        if std::io::Error::last_os_error().kind() == std::io::ErrorKind::NotFound {
            Ok(false)
        } else {
            Err(Error::Unavailable)
        }
    }
    pub(super) fn replace(&self, name: &str, bytes: &[u8], immutable: bool) -> Result<()> {
        let temporary = format!("pending-{}", Uuid::new_v4());
        let mut file = self.open_file(&temporary, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)?;
        file.set_permissions(std::fs::Permissions::from_mode(0o640))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        let source = CString::new(temporary).map_err(|_| Error::Invalid)?;
        let target = CString::new(name).map_err(|_| Error::Invalid)?;
        // SAFETY: both names and directory descriptors are valid. NOREPLACE
        // makes immutable revisions atomic without introducing hard links.
        let rc = unsafe {
            libc::renameat2(
                self.directory.as_raw_fd(),
                source.as_ptr(),
                self.directory.as_raw_fd(),
                target.as_ptr(),
                if immutable { libc::RENAME_NOREPLACE } else { 0 },
            )
        };
        if rc != 0 {
            // SAFETY: source is an opaque name generated in this owned directory.
            unsafe {
                libc::unlinkat(self.directory.as_raw_fd(), source.as_ptr(), 0);
            }
            return Err(Error::Unavailable);
        }
        self.directory.sync_all()?;
        Ok(())
    }
}
impl Lock {
    pub(super) fn require_operator(&self) -> Result<()> {
        self.root.require_operator()
    }

    /// An owned pin must still refer to the configured pathname, not a renamed
    /// directory whose old descriptor and flock happen to remain alive.
    pub(super) fn recheck_path(&self) -> Result<()> {
        self.root.recheck_path()?;
        let current = self.root.open_file("lock", libc::O_RDONLY)?;
        let expected = self.file.metadata()?;
        let actual = current.metadata()?;
        if (expected.dev(), expected.ino()) != (actual.dev(), actual.ino()) {
            return Err(Error::Changed);
        }
        Ok(())
    }
}
