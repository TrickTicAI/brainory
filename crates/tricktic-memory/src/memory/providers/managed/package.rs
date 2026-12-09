//! ADE artifacts/extract + storage port: complete payload, no links, bounded
//! extraction, immutable per-version directories and file-by-file revalidation.
use super::*;
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Component, Path},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct FileRecord {
    bytes: u64,
    sha256: String,
    executable: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(in crate::memory::providers) struct Package {
    pub release: source::Release,
    pub directory: PathBuf,
    files: BTreeMap<PathBuf, FileRecord>,
}
/// Create missing ancestors without changing an existing directory's modes.
/// Every ancestor must be a real directory, never a symlink.
pub(super) fn private_tree(path: &Path) -> Result<()> {
    let mut current = PathBuf::new();
    for part in path.components() {
        if matches!(part, Component::ParentDir | Component::CurDir) {
            return Err(Error::Integrity);
        }
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => return Err(Error::Integrity),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::DirBuilder::new().mode(0o700).create(&current)?;
            }
            Err(e) => return Err(e.into()),
        }
    }
    private_dir(path)
}
pub(super) fn private_dir(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() && m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o077 == 0 => {
            Ok(())
        }
        Ok(_) => Err(Error::Integrity),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::DirBuilder::new().mode(0o700).create(path)?;
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}
fn relative(path: &Path) -> Result<()> {
    if path.as_os_str().is_empty()
        || path.components().count() > 32
        || path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        || path.to_string_lossy().contains(['\\', ':'])
    {
        return Err(Error::Integrity);
    }
    Ok(())
}
fn write_file(
    root: &Path,
    path: &Path,
    reader: &mut dyn Read,
    size: u64,
    executable: bool,
) -> Result<FileRecord> {
    relative(path)?;
    let mut parent = root.to_owned();
    if let Some(p) = path.parent() {
        for component in p.components() {
            parent.push(component);
            private_dir(&parent)?;
        }
    }
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(root.join(path))?;
    let mut input = reader.take(size + 1);
    let mut hash = Sha256::new();
    let mut total = 0u64;
    let mut buffer = [0u8; 65536];
    loop {
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > size {
            return Err(Error::Integrity);
        }
        f.write_all(&buffer[..n])?;
        hash.update(&buffer[..n]);
    }
    if total != size {
        return Err(Error::Integrity);
    }
    f.set_permissions(fs::Permissions::from_mode(if executable {
        0o500
    } else {
        0o400
    }))?;
    f.sync_all()?;
    Ok(FileRecord {
        bytes: size,
        sha256: format!("{:x}", hash.finalize()),
        executable,
    })
}
impl Package {
    pub fn reuse(root: &Path, release: &source::Release) -> Result<Option<Self>> {
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !name.starts_with('.') || !name.ends_with(".json") || !entry.file_type()?.is_file() {
                continue;
            }
            let file = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(entry.path())?;
            if file.metadata()?.len() > 32 * 1024 * 1024 {
                continue;
            }
            let Ok(package) = serde_json::from_reader::<_, Self>(file) else {
                continue;
            };
            if package.directory.parent() != Some(root)
                || package
                    .directory
                    .file_name()
                    .is_none_or(|n| name != format!(".{}.json", n.to_string_lossy()))
                || !same_release(&package.release, release)
            {
                continue;
            }
            if package.verify().is_ok() {
                return Ok(Some(package));
            }
        }
        Ok(None)
    }
    pub fn executable(&self) -> PathBuf {
        self.directory.join(&self.release.executable)
    }
    pub fn stage(root: &Path, release: source::Release, bytes: Vec<u8>) -> Result<Self> {
        if !source::valid_version(&release.version) {
            return Err(Error::InvalidTarget);
        }
        if bytes.len() as u64 != release.bytes || digest(&bytes) != release.sha256 {
            return Err(Error::Integrity);
        }
        relative(Path::new(&release.executable))?;
        private_dir(root)?;
        // Stage can outlive a cancelled async transaction. Own its root lease
        // here until the complete sidecar is durable, and coalesce installers.
        let _operation = super::retention::lock(root, libc::LOCK_SH)?;
        let install = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(root.join(".install"))?;
        use std::os::fd::AsRawFd;
        if unsafe { libc::flock(install.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(Error::Storage);
        }
        if let Some(package) = Self::reuse(root, &release)? {
            return Ok(package);
        }
        // Unique immutable package identities avoid concurrent staging collisions;
        // only a committed state record publishes one to future calls.
        let directory = root.join(format!(
            "{}-{}",
            release.version,
            memory_protocol::Uuid::new_v4()
        ));
        private_dir(&directory)?;
        let mut files = BTreeMap::new();
        if release.archive {
            let decoder = flate2::read::MultiGzDecoder::new(bytes.as_slice());
            // Includes tar headers/trailers, so decompression bombs are bounded too.
            let mut archive = tar::Archive::new(decoder.take(1024 * 1024 * 1024 + 1));
            let mut total = 0u64;
            let mut count = 0usize;
            for entry in archive.entries()? {
                let mut entry = entry?;
                count += 1;
                if count > 100_000 {
                    return Err(Error::Limit);
                }
                let path = entry.path()?.into_owned();
                relative(&path)?;
                let kind = entry.header().entry_type();
                // tar's default iterator handles extension headers. Reject
                // links/devices and require the resolved path to remain local.
                if kind.is_dir() {
                    let mut parent = directory.clone();
                    for component in path.components() {
                        parent.push(component);
                        private_dir(&parent)?;
                    }
                    continue;
                }
                if !kind.is_file() {
                    return Err(Error::Integrity);
                }
                let size = entry.size();
                total = total.checked_add(size).ok_or(Error::Limit)?;
                if size > source::MAX_PACKAGE as u64 || total > 1024 * 1024 * 1024 {
                    return Err(Error::Limit);
                }
                let executable = entry.header().mode()? & 0o111 != 0;
                if files.contains_key(&path) {
                    return Err(Error::Integrity);
                }
                let record = write_file(&directory, &path, &mut entry, size, executable)?;
                files.insert(path, record);
            }
            // Consume gzip CRC and reject hidden concatenated payloads.
            let mut tail = archive.into_inner();
            let mut buffer = [0u8; 8192];
            loop {
                let n = tail.read(&mut buffer)?;
                if n == 0 {
                    break;
                }
                if buffer[..n].iter().any(|b| *b != 0) {
                    return Err(Error::Integrity);
                }
            }
            if tail.limit() == 0 {
                return Err(Error::Limit);
            }
        } else {
            files.insert(
                PathBuf::from(&release.executable),
                write_file(
                    &directory,
                    Path::new(&release.executable),
                    &mut bytes.as_slice(),
                    bytes.len() as u64,
                    true,
                )?,
            );
        }
        let package = Self {
            release,
            directory,
            files,
        };
        Self::seal_dirs(&package.directory)?;
        package.verify()?;
        let manifest = root.join(format!(
            ".{}.json",
            package
                .directory
                .file_name()
                .ok_or(Error::Storage)?
                .to_string_lossy()
        ));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(manifest)?;
        file.write_all(&serde_json::to_vec(&package)?)?;
        file.sync_all()?;
        fs::File::open(root)?.sync_all()?;
        Ok(package)
    }
    fn seal_dirs(root: &Path) -> Result<()> {
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                Self::seal_dirs(&entry.path())?;
            }
        }
        fs::set_permissions(root, fs::Permissions::from_mode(0o500))?;
        fs::File::open(root)?.sync_all()?;
        Ok(())
    }
    pub fn verify(&self) -> Result<()> {
        fn walk(
            root: &Path,
            path: &Path,
            found: &mut BTreeMap<PathBuf, FileRecord>,
            depth: usize,
        ) -> Result<()> {
            let meta = fs::symlink_metadata(root.join(path))?;
            if !meta.is_dir()
                || meta.uid() != unsafe { libc::geteuid() }
                || meta.mode() & 0o7777 != 0o500
                || depth > 32
            {
                return Err(Error::Integrity);
            }
            for entry in fs::read_dir(root.join(path))? {
                let entry = entry?;
                let rel = path.join(entry.file_name());
                if entry.file_type()?.is_dir() {
                    walk(root, &rel, found, depth + 1)?;
                } else {
                    if !entry.file_type()?.is_file() || found.len() >= 100_000 {
                        return Err(Error::Integrity);
                    }
                    let f = fs::OpenOptions::new()
                        .read(true)
                        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                        .open(entry.path())?;
                    let m = f.metadata()?;
                    let mode = m.mode() & 0o7777;
                    if !matches!(mode, 0o400 | 0o500)
                        || m.nlink() != 1
                        || m.uid() != unsafe { libc::geteuid() }
                        || m.len() > source::MAX_PACKAGE as u64
                    {
                        return Err(Error::Integrity);
                    }
                    let mut h = Sha256::new();
                    let mut r = f.take(m.len() + 1);
                    let mut buf = [0u8; 65536];
                    loop {
                        let n = r.read(&mut buf)?;
                        if n == 0 {
                            break;
                        }
                        h.update(&buf[..n]);
                    }
                    found.insert(
                        rel,
                        FileRecord {
                            bytes: m.len(),
                            sha256: format!("{:x}", h.finalize()),
                            executable: mode == 0o500,
                        },
                    );
                }
            }
            Ok(())
        }
        if self
            .files
            .values()
            .try_fold(0u64, |n, f| n.checked_add(f.bytes))
            .is_none_or(|n| n > 1024 * 1024 * 1024)
        {
            return Err(Error::Limit);
        }
        let mut found = BTreeMap::new();
        walk(&self.directory, Path::new(""), &mut found, 0)?;
        if found.len() != self.files.len()
            || self.files.is_empty()
            || !self
                .files
                .get(Path::new(&self.release.executable))
                .is_some_and(|r| r.executable)
            || self.files.iter().any(|(p, r)| {
                found.get(p).is_none_or(|f| {
                    f.bytes != r.bytes || f.sha256 != r.sha256 || f.executable != r.executable
                })
            })
        {
            return Err(Error::Integrity);
        }
        Ok(())
    }
}

/// URL redirects may change; the authenticated payload identity must not.
pub(super) fn same_release(a: &source::Release, b: &source::Release) -> bool {
    a.version == b.version
        && a.sha256 == b.sha256
        && a.bytes == b.bytes
        && a.executable == b.executable
        && a.archive == b.archive
}
