//! EX-67: the reference worker a service composition binds. Which bindings
//! index which local checkout is private server-held configuration, read from
//! one owner-only file; it never reaches HTTP. Every read re-authorizes the
//! checkout against the job's own scope (`git::Checkout::authorized`).
use super::*;
use crate::memory::{
    jobs::registry::{Failure, Registry},
    ports::{Permit, Repository},
    runtime_authority::RuntimeAuthority,
};
use memory_protocol::memory::{Dispatch, DispatchReply};
use std::{
    collections::BTreeMap,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

/// The environment variable naming the checkout configuration file.
pub const CONFIG_ENV: &str = "TRICKTIC_MEMORY_REFERENCE_CHECKOUTS";
pub const CONTRACT: &str = "tricktic.memory.reference-checkouts.v1";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    contract: String,
    /// Every checkout lives below this directory.
    allowed_root: PathBuf,
    checkouts: Vec<Entry>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    binding_id: Uuid,
    root: PathBuf,
    repository: String,
    #[serde(default = "main_ref")]
    main_ref: String,
    #[serde(default = "board_ref")]
    board_ref: String,
}
fn main_ref() -> String {
    "refs/heads/main".into()
}
fn board_ref() -> String {
    "refs/heads/orchestration".into()
}
struct Checkout {
    root: PathBuf,
    repository: String,
    main_ref: String,
    board_ref: String,
}

/// Configured checkouts by binding.
pub struct Checkouts {
    allowed_root: PathBuf,
    by_binding: BTreeMap<Uuid, Checkout>,
}
impl Checkouts {
    /// The configuration named by [`CONFIG_ENV`], if any. A named file that is
    /// missing, shared or malformed is an error, not "no references".
    pub fn from_env() -> Result<Option<Arc<Self>>> {
        match std::env::var_os(CONFIG_ENV) {
            None => Ok(None),
            Some(path) => Self::load(Path::new(&path)).map(|c| Some(Arc::new(c))),
        }
    }
    pub fn load(path: &Path) -> Result<Self> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(|_| Error::Unavailable)?;
        let meta = file.metadata().map_err(|_| Error::Unavailable)?;
        // SAFETY: geteuid has no arguments or preconditions.
        if !meta.is_file()
            || meta.mode() & 0o077 != 0
            || meta.uid() != unsafe { libc::geteuid() }
            || meta.len() > 65536
        {
            return Err(Error::Invalid);
        }
        let mut bytes = Vec::new();
        file.take(65537)
            .read_to_end(&mut bytes)
            .map_err(|_| Error::Unavailable)?;
        Self::parse(&bytes)
    }
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > 65536 {
            return Err(Error::Invalid);
        }
        let file: File = serde_json::from_slice(bytes).map_err(|_| Error::Invalid)?;
        if file.contract != CONTRACT
            || !file.allowed_root.is_absolute()
            || file.checkouts.len() > 1000
        {
            return Err(Error::Invalid);
        }
        let mut by_binding = BTreeMap::new();
        for e in file.checkouts {
            let checkout = Checkout {
                root: e.root,
                repository: e.repository,
                main_ref: e.main_ref,
                board_ref: e.board_ref,
            };
            // Validate the shape now; the real repository_id comes from the
            // binding, so any non-nil placeholder stands in for it here.
            Identity {
                repository_id: Uuid::from_u128(1),
                repository: checkout.repository.clone(),
                main_ref: checkout.main_ref.clone(),
                board_ref: checkout.board_ref.clone(),
            }
            .validate()?;
            if !checkout.root.is_absolute()
                || !checkout.root.starts_with(&file.allowed_root)
                || by_binding.insert(e.binding_id, checkout).is_some()
            {
                return Err(Error::Invalid);
            }
        }
        Ok(Self {
            allowed_root: file.allowed_root,
            by_binding,
        })
    }
    /// The identity a binding's checkout is registered under, if configured.
    pub fn identity(&self, s: &Scope) -> Option<Identity> {
        self.identity_for(s.binding_id, s.repository_id)
    }
    pub fn identity_for(&self, binding: Uuid, repository: Option<Uuid>) -> Option<Identity> {
        let c = self.by_binding.get(&binding)?;
        Some(Identity {
            repository_id: repository?,
            repository: c.repository.clone(),
            main_ref: c.main_ref.clone(),
            board_ref: c.board_ref.clone(),
        })
    }
    fn authorized(
        &self,
        p: &Permit<'_>,
        id: &Identity,
    ) -> std::result::Result<git::Checkout, Failure> {
        let scope = &p.reference.scope;
        if self.identity(scope).as_ref() != Some(id) {
            return Err(Failure::Refused);
        }
        let c = self
            .by_binding
            .get(&scope.binding_id)
            .ok_or(Failure::Refused)?;
        git::Checkout::authorized(&c.root, &self.allowed_root, scope, id.clone())
            .map_err(|_| Failure::Unavailable)
    }
}
#[async_trait::async_trait]
impl Repository for Checkouts {
    async fn observe(
        &self,
        p: &Permit<'_>,
        id: &Identity,
    ) -> std::result::Result<Commits, Failure> {
        self.authorized(p, id)?.observe(p, id).await
    }
    async fn page(
        &self,
        p: &Permit<'_>,
        id: &Identity,
        commits: &Commits,
        excluded: &[String],
        page: i64,
    ) -> std::result::Result<Value, Failure> {
        self.authorized(p, id)?
            .page(p, id, commits, excluded, page)
            .await
    }
}

/// A bound reference worker: the job submitter and the configured checkouts.
#[derive(Clone)]
pub struct Bound {
    pub worker: jobs::Worker,
    pub checkouts: Arc<Checkouts>,
}
impl Bound {
    /// The submitter a service process uses: the refresh handler registered on
    /// the service's own runtime authority. The worker process registers the
    /// same handler with [`register`] to run the jobs.
    pub fn compose(context: RuntimeAuthority, checkouts: Arc<Checkouts>) -> jobs::Result<Self> {
        let mut registry = Registry::for_context(context.clone());
        register(&mut registry, checkouts.clone())?;
        Ok(Self {
            worker: jobs::Worker::with_context(context, registry)?,
            checkouts,
        })
    }
}
/// Register the refresh handler over the configured checkouts.
pub fn register(registry: &mut Registry, checkouts: Arc<Checkouts>) -> jobs::Result<()> {
    jobs::processing::reference_refresh::register(registry, checkouts)
}
impl References {
    /// Adapter dispatch with a bound worker. A configured checkout whose
    /// binding has no reference source yet reports revision 0, and a refresh
    /// at revision 0 registers it first.
    pub async fn dispatch_bound(&self, mut r: Dispatch, bound: &Bound) -> Result<DispatchReply> {
        let path = r
            .path
            .strip_prefix("/api/memory/v1")
            .or_else(|| r.path.strip_prefix("/api/v1/memory"))
            .unwrap_or(&r.path)
            .to_owned();
        let identity = bound.checkouts.identity(&r.scope);
        match (r.method.as_str(), path.as_str(), identity) {
            ("GET", "/references/status", Some(_)) => {
                let mut reply = self
                    .dispatch_with_worker(r, Some((&bound.worker, bound.checkouts.as_ref())))
                    .await?;
                if reply.body.get("source_revision").is_none() {
                    reply.body["source_revision"] = json!(0);
                    reply.body["refresh_available"] = json!(
                        reply.fence.mode == Mode::Learn
                            && !reply.fence.paused
                            && !reply.scope.read_only
                            && reply
                                .scope
                                .capabilities
                                .iter()
                                .any(|c| c == "memory.manage_content")
                    );
                }
                Ok(reply)
            }
            ("POST", "/references/refresh", Some(identity))
                if r.expected_revision.as_deref().map(|v| v.trim_matches('"')) == Some("0") =>
            {
                if self.registered(&r.scope, &r.fence).await? {
                    return Err(Error::Conflict);
                }
                let source = self.register(&r.scope, &r.fence, identity).await?;
                r.expected_revision = Some(source.revision.to_string());
                self.dispatch_with_worker(r, Some((&bound.worker, bound.checkouts.as_ref())))
                    .await
            }
            _ => {
                self.dispatch_with_worker(r, Some((&bound.worker, bound.checkouts.as_ref())))
                    .await
            }
        }
    }
    async fn registered(&self, s: &Scope, f: &Fence) -> Result<bool> {
        let mut a = self.store.access(s, f, "memory.inspect", false).await?;
        let found: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM memory_reference_sources WHERE binding_id=$1 AND repository_id=$2)",
        )
        .bind(s.binding_id)
        .bind(s.repository_id)
        .fetch_one(&mut *a.tx)
        .await?;
        a.commit().await?;
        Ok(found)
    }
}
