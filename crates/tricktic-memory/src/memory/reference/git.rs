//! Bounded immutable object reads from an explicitly scoped host/cloud checkout.
use super::*;
use crate::memory::{
    jobs::registry::Failure,
    ports::{Permit, Repository},
};
use parser::*;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};
mod objects;
mod page;
pub use page::page_snapshot;
const MAX_OUTPUT: usize = 32 * 1024 * 1024;
#[derive(Clone)]
pub struct Checkout {
    root: PathBuf,
    identity: Identity,
    binding: Uuid,
    tenant: Uuid,
    marker: (u64, u64),
    pub history_limit: usize,
}
impl Checkout {
    pub fn identity(&self) -> &Identity {
        &self.identity
    }
    /// Called with trusted server config. Authorization binds exact root and principal.
    pub fn authorized(
        root: &Path,
        allowed_root: &Path,
        s: &Scope,
        identity: Identity,
    ) -> Result<Self> {
        use std::os::unix::fs::MetadataExt;
        identity.validate()?;
        let allowed = allowed_root.canonicalize().map_err(|_| Error::Invalid)?;
        let root = root.canonicalize().map_err(|_| Error::Invalid)?;
        if !root.starts_with(&allowed)
            || root == allowed
            || s.repository_id != Some(identity.repository_id)
        {
            return Err(Error::Denied);
        }
        let meta = std::fs::metadata(root.join(".git")).map_err(|_| Error::Invalid)?;
        // Worktree .git pointers would escape this configured object boundary.
        if !meta.is_dir()
            || std::fs::symlink_metadata(root.join(".git"))
                .map_err(|_| Error::Invalid)?
                .file_type()
                .is_symlink()
        {
            return Err(Error::Denied);
        }
        Ok(Self {
            root,
            identity,
            binding: s.binding_id,
            tenant: s.tenant_id,
            marker: (meta.dev(), meta.ino()),
            history_limit: 200,
        })
    }
    fn authorize(&self, p: &Permit<'_>, id: &Identity) -> std::result::Result<(), Failure> {
        use std::os::unix::fs::MetadataExt;
        let m =
            std::fs::symlink_metadata(self.root.join(".git")).map_err(|_| Failure::Unavailable)?;
        if id != &self.identity
            || p.reference.scope.binding_id != self.binding
            || p.reference.scope.tenant_id != self.tenant
            || p.reference.scope.repository_id != Some(id.repository_id)
            || p.reference.workspace_id.is_some()
            || p.reference.observation_id.is_some()
            || !m.is_dir()
            || (m.dev(), m.ino()) != self.marker
            || self.root.canonicalize().map_err(|_| Failure::Unavailable)? != self.root
        {
            return Err(Failure::Refused);
        }
        // Object alternates and symlinked object stores can escape the scoped checkout.
        if self.root.join(".git/objects/info/alternates").exists() {
            return Err(Failure::Refused);
        }
        for path in [".git/objects", ".git/refs"] {
            if std::fs::symlink_metadata(self.root.join(path))
                .map_err(|_| Failure::Unavailable)?
                .file_type()
                .is_symlink()
            {
                return Err(Failure::Refused);
            }
        }
        Ok(())
    }
    async fn command(
        &self,
        args: &[&str],
        input: Option<Vec<u8>>,
    ) -> std::result::Result<Vec<u8>, Failure> {
        let mut command = Command::new("git");
        command
            .arg("--no-pager")
            .arg("-c")
            .arg("core.fsmonitor=false")
            .arg("-C")
            .arg(&self.root)
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_OBJECT_DIRECTORY")
            .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = command.spawn().map_err(|_| Failure::Unavailable)?;
        let mut stdin = child.stdin.take().ok_or(Failure::Unavailable)?;
        let stdout = child.stdout.take().ok_or(Failure::Unavailable)?;
        let work = async {
            let write = async {
                if let Some(input) = input {
                    stdin
                        .write_all(&input)
                        .await
                        .map_err(|_| Failure::Unavailable)?;
                }
                drop(stdin);
                Ok::<_, Failure>(())
            };
            let read = async {
                let mut bytes = Vec::new();
                stdout
                    .take((MAX_OUTPUT + 1) as u64)
                    .read_to_end(&mut bytes)
                    .await
                    .map_err(|_| Failure::Unavailable)?;
                Ok::<_, Failure>(bytes)
            };
            let (_, bytes) = tokio::try_join!(write, read)?;
            if bytes.len() > MAX_OUTPUT {
                return Err(Failure::Permanent);
            }
            let status = child.wait().await.map_err(|_| Failure::Unavailable)?;
            if !status.success() {
                return Err(Failure::Unavailable);
            }
            Ok(bytes)
        };
        tokio::time::timeout(Duration::from_secs(4), work)
            .await
            .map_err(|_| Failure::Timeout)?
    }
    async fn resolve(&self, reference: &str) -> std::result::Result<String, Failure> {
        let b = self
            .command(
                &[
                    "rev-parse",
                    "--verify",
                    "--end-of-options",
                    &format!("{reference}^{{commit}}"),
                ],
                None,
            )
            .await?;
        let c = String::from_utf8(b)
            .map_err(|_| Failure::InvalidOutput)?
            .trim()
            .to_string();
        if !valid_commit(&c) {
            return Err(Failure::InvalidOutput);
        }
        Ok(c)
    }
}
#[async_trait::async_trait]
impl Repository for Checkout {
    async fn observe(
        &self,
        p: &Permit<'_>,
        id: &Identity,
    ) -> std::result::Result<Commits, Failure> {
        self.authorize(p, id)?;
        Ok(Commits {
            main: self.resolve(&id.main_ref).await?,
            board: match self.resolve(&id.board_ref).await {
                Ok(c) => Some(c),
                Err(Failure::Unavailable) => None,
                Err(e) => return Err(e),
            },
        })
    }
    async fn page(
        &self,
        p: &Permit<'_>,
        id: &Identity,
        commits: &Commits,
        excluded: &[String],
        page: i64,
    ) -> std::result::Result<Value, Failure> {
        self.authorize(p, id)?;
        if !(0..4096).contains(&page)
            || excluded.len() > 1000
            || excluded.iter().any(|x| !valid_path(x))
        {
            return Err(Failure::Refused);
        }
        let snapshot = self.snapshot(commits, excluded).await?;
        page_snapshot(&snapshot, page)
    }
}
