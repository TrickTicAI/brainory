//! Codex on the owner's ChatGPT subscription (EX-33): connected by device
//! login. Memory manages the CLI; account sign-in and model selection remain
//! explicit. The CLI makes the provider request, without a local HTTP gateway.
use super::*;
use crate::memory::{
    ports::Permit,
    providers::{
        catalog,
        credentials::{
            login::{Document, Held, Logins, MAX_DOCUMENT_BYTES},
            Custody, Material, CODEX_SUBSCRIPTION,
        },
    },
};
use adapters::{Adapter, Class, Failure};
use memory_protocol::Uuid;
use std::path::PathBuf;
mod api;
mod device;
mod process;
mod report;

pub const PROVIDER: &str = "codex-subscription";
/// The list (`catalog::Source`) a connected login's models are read from.
pub const SOURCE: &str = "codex-subscription";
pub const CATALOG: &str = "tricktic.codex-subscription.2026-10-11.v1";
pub const REVISION: &str = "codex-cli.0.160.0.contract.v1";
// REVISION identifies the stable Memory wire contract, not a CLI version pin.
/// Provider model IDs are opaque, bounded CLI argument values, not release names.
fn model_id(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= 200
        && model.as_bytes()[0].is_ascii_alphanumeric()
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        && !model.contains("..")
}
// Egress policy identity for the CLI's own request to the provider.
pub const ENDPOINT: &str = "https://chatgpt.com/backend-api/codex/responses";
const REGION: &str = "provider-global";
/// One headless run is one turn.
const MAX_TURNS: u32 = 1;
const MAX_EVENT_BYTES: usize = 262_144;
const MAX_CATALOG_BYTES: usize = 4_194_304;
/// How long a call waits for another run's renewal before giving its place up.
const RENEWAL_WAIT: Duration = Duration::from_secs(30);

fn selection(model: &str) -> Model {
    Model {
        provider: PROVIDER.into(),
        model: model.into(),
        model_revision: REVISION.into(),
        catalog_revision: CATALOG.into(),
        capability: Capability::StructuredGeneration,
        parameters: Default::default(),
        placement: Placement::Cloud,
        endpoint: ENDPOINT.into(),
        region: REGION.into(),
        credential: None,
        space: None,
    }
}

pub(in crate::memory::providers) struct Inner {
    executable: PathBuf,
    managed: Option<crate::memory::providers::managed::Manager>,
    managed_default: bool,
    scratch: PathBuf,
    timeout: Duration,
    logins: Logins,
    device: device::Device,
}
/// The adapter and the account's login flow share one composition.
#[derive(Clone)]
pub struct CodexSubscription(Arc<Inner>, Option<catalog::Book>);
impl CodexSubscription {
    /// Both paths are operator-owned composition, never client request fields.
    /// The login is read from and renewed in the account's sealed custody.
    pub fn new(
        executable: PathBuf,
        scratch: PathBuf,
        pool: sqlx::PgPool,
        custody: Arc<Custody>,
    ) -> Result<Self> {
        if !executable.is_absolute() || !scratch.is_absolute() {
            return Err(Error::Invalid);
        }
        Ok(Self(
            Arc::new(Inner {
                executable,
                managed: None,
                managed_default: false,
                scratch,
                timeout: Duration::from_millis(MAX_TIMEOUT_MS.into()),
                logins: Logins::new(pool, custody),
                device: device::Device::new(device::WINDOW),
            }),
            None,
        ))
    }
    pub fn managed(
        manager: crate::memory::providers::managed::Manager,
        _scratch: PathBuf,
        pool: sqlx::PgPool,
        custody: Arc<Custody>,
    ) -> Result<Self> {
        let scratch = manager.scratch();
        let mut adapter = Self::new(PathBuf::from("/managed-codex"), scratch, pool, custody)?;
        let inner = Arc::get_mut(&mut adapter.0).expect("new adapter");
        inner.managed = Some(manager);
        inner.managed_default = true;
        Ok(adapter)
    }
    pub fn with_management(mut self, manager: crate::memory::providers::managed::Manager) -> Self {
        let inner = Arc::get_mut(&mut self.0).expect("new profile adapter");
        inner.scratch = manager.scratch();
        inner.managed = Some(manager);
        self
    }
    /// A shorter time for the owner to approve a sign-in than the provider's
    /// fifteen minutes, for tests that run the built service. Never longer.
    pub fn with_login_window(mut self, window: Duration) -> Self {
        if let Some(inner) = Arc::get_mut(&mut self.0) {
            inner.device = device::Device::new(window.min(device::WINDOW));
        }
        self
    }
    /// Short login window and call deadline for the fake-executable tests.
    #[cfg(test)]
    pub(crate) fn fixture(
        executable: PathBuf,
        scratch: PathBuf,
        pool: sqlx::PgPool,
        window: Duration,
        timeout: Duration,
    ) -> Self {
        Self(
            Arc::new(Inner {
                executable,
                managed: None,
                managed_default: false,
                scratch,
                timeout,
                logins: Logins::new(pool, Arc::new(Custody::fixture())),
                device: device::Device::new(window),
            }),
            None,
        )
    }
    #[cfg(test)]
    pub(crate) fn with_managed_fixture(
        self,
        manager: crate::memory::providers::managed::Manager,
    ) -> Self {
        Self(
            Arc::new(Inner {
                executable: self.0.executable.clone(),
                scratch: manager.scratch(),
                timeout: self.0.timeout,
                logins: self.0.logins.clone(),
                device: device::Device::new(device::WINDOW),
                managed: Some(manager),
                managed_default: true,
            }),
            self.1,
        )
    }
    #[cfg(test)]
    pub(crate) fn logins(&self) -> &Logins {
        &self.0.logins
    }
    #[cfg(test)]
    pub(crate) fn selection(model: &str) -> Model {
        selection(model)
    }
    /// Attach the same discovered catalog used by the account's role picker.
    /// Sources are registered before attaching the book, avoiding an Arc cycle.
    pub fn with_catalog(mut self, book: catalog::Book) -> Self {
        self.1 = Some(book);
        self
    }
    fn accepts(m: &Model) -> bool {
        model_id(&m.model) && *m == selection(&m.model)
    }
}

enum Job {
    Generate { model: Box<Model>, input: Value },
    Models,
}
enum Done {
    Reply(Box<adapters::Reply>),
    Models(Vec<Value>),
}
/// A private home holding a copy of the login for one run.
struct Session {
    home: process::Home,
    held: Held,
    /// Held when this run may renew the login, so no other run does.
    turn: Option<sqlx::Transaction<'static, sqlx::Postgres>>,
}
impl Inner {
    async fn using_managed(&self, tenant: Uuid) -> std::result::Result<bool, Failure> {
        match &self.managed {
            Some(manager) => Ok(self.managed_default
                || manager
                    .has_policy(tenant, crate::memory::providers::managed::Tool::Codex)
                    .await
                    .map_err(|_| Failure::Unavailable)?),
            None => Ok(false),
        }
    }
    async fn login_executable(
        &self,
        tenant: Uuid,
    ) -> std::result::Result<crate::memory::providers::managed::Executable, Failure> {
        match &self.managed {
            Some(manager) if self.using_managed(tenant).await? => manager
                .select(
                    tenant,
                    crate::memory::providers::managed::Tool::Codex,
                    false,
                    |_| async { Ok(()) },
                )
                .await
                .map_err(|_| Failure::Unavailable),
            _ => Ok(crate::memory::providers::managed::Executable::external(
                self.executable.clone(),
            )),
        }
    }
    async fn open(&self, tenant: Uuid) -> std::result::Result<Session, Failure> {
        if let Some(manager) = &self.managed {
            manager.ensure_storage().map_err(|_| Failure::Unavailable)?;
        }
        let deadline = tokio::time::Instant::now() + RENEWAL_WAIT;
        loop {
            let held = self
                .logins
                .held(tenant)
                .await
                .map_err(|_| Failure::Unavailable)?
                .ok_or(Failure::Credentials)?;
            if held.lost {
                return Err(Failure::Reported(report::lost()));
            }
            let document = Document::parse(&held.document.0).ok_or(Failure::Credentials)?;
            let turn = if document.due(time::OffsetDateTime::now_utc()) {
                let turn = self
                    .logins
                    .turn(tenant)
                    .await
                    .map_err(|_| Failure::Unavailable)?;
                // Read again under the turn: the run before may have renewed.
                let current = match &turn {
                    Some(_) => self
                        .logins
                        .held(tenant)
                        .await
                        .map_err(|_| Failure::Unavailable)?,
                    None => None,
                };
                if current.is_none_or(|c| c.id != held.id || c.revision != held.revision) {
                    if let Some(turn) = turn {
                        let _ = turn.rollback().await;
                    }
                    // Nothing was sent; the caller may try again.
                    if tokio::time::Instant::now() >= deadline {
                        return Err(Failure::NotSent);
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    continue;
                }
                turn
            } else {
                None
            };
            let home = process::Home::new(&self.scratch, "memory")?;
            home.write_login(&held.document.0)?;
            return Ok(Session { home, held, turn });
        }
    }
    /// Keeps whatever login the CLI left behind, then settles a refusal:
    /// `true` when the stored login itself was refused and is now marked so.
    async fn close(&self, tenant: Uuid, session: Session, refused: bool) -> bool {
        let Session { home, held, turn } = session;
        let mut revision = held.revision;
        if let Some(after) = home.read_login() {
            if after.0 != held.document.0
                && Document::parse(&after.0).is_some()
                && self.logins.renew(tenant, &held, &after.0).await == Ok(true)
            {
                revision += 1;
            }
        }
        let lost = refused
            && self
                .logins
                .lose(tenant, held.id, revision)
                .await
                .unwrap_or(false);
        if let Some(turn) = turn {
            let _ = turn.commit().await;
        }
        lost
    }
    async fn session(
        &self,
        tenant: Uuid,
        job: Job,
        dropped: tokio::sync::oneshot::Receiver<()>,
    ) -> std::result::Result<Done, Failure> {
        let managed = self.using_managed(tenant).await?;
        let session = self.open(tenant).await?;
        let work = async {
            match &job {
                Job::Generate { model, input } => {
                    let r = request(input).map_err(|_| Failure::Unavailable)?;
                    let qualification_home = &session.home;
                    let executable = if let Some(manager) =
                        self.managed.as_ref().filter(|_| managed)
                    {
                        if r.mode.recall_time() {
                            // Qualification sends its own inference. Never hide that
                            // extra dispatch inside the researcher's call/deadline budget.
                            manager
                                .select_active(
                                    tenant,
                                    crate::memory::providers::managed::Tool::Codex,
                                )
                                .await
                                .map_err(|_| Failure::Unavailable)?
                        } else {
                            manager.select(tenant, crate::memory::providers::managed::Tool::Codex, true, |path| async move {
                            let input = synthetic(Mode::Distill);
                            let r = request(&input).map_err(|_| crate::memory::providers::managed::Error::AuthenticatedProbe)?;
                            let out = process::generate(self, &path, qualification_home, model, &r).await
                                .map_err(|_| crate::memory::providers::managed::Error::AuthenticatedProbe)?;
                            report::decode(model, &input, &out)
                                .map(|_| ()).map_err(|_| crate::memory::providers::managed::Error::AuthenticatedProbe)
                        }).await.map_err(|_| Failure::Unavailable)?
                        }
                    } else {
                        crate::memory::providers::managed::Executable::external(
                            self.executable.clone(),
                        )
                    };
                    let out =
                        process::generate(self, &executable, &session.home, model, &r).await?;
                    report::decode(model, input, &out)
                        .map(|reply| Done::Reply(Box::new(reply)))
                        .map_err(Failure::Reported)
                }
                Job::Models => {
                    let executable = self.login_executable(tenant).await?;
                    let out = process::models(self, &executable, &session.home).await?;
                    report::catalog(&out)
                        .map(Done::Models)
                        .map_err(Failure::Reported)
                }
            }
        };
        let result = tokio::select! {
            result = work => result,
            // The caller went away. Dropping the work stops the CLI.
            _ = dropped => Err(Failure::Unknown),
        };
        let refused = matches!(&result, Err(Failure::Reported(r)) if r.class == Class::Credentials);
        let lost = self.close(tenant, session, refused).await;
        match result {
            // The provider refused a copy that another run had already
            // replaced. The stored login is newer and was not refused.
            Err(_) if refused && !lost => Err(Failure::Reported(report::renewed_elsewhere())),
            other => other,
        }
    }
}
impl CodexSubscription {
    /// Runs apart from the caller, so a cancelled or timed-out call still
    /// stops the CLI and keeps a login it renewed before it was stopped.
    async fn run(&self, tenant: Uuid, job: Job) -> std::result::Result<Done, Failure> {
        let inner = self.0.clone();
        let (alive, dropped) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(async move { inner.session(tenant, job, dropped).await });
        let result = task.await.map_err(|_| Failure::Unknown)?;
        drop(alive);
        result
    }
    /// The connected login's models, for the role picker.
    pub(in crate::memory::providers) async fn models(
        &self,
        tenant: Uuid,
    ) -> std::result::Result<Vec<Value>, Failure> {
        match self.run(tenant, Job::Models).await? {
            Done::Models(models) => Ok(models),
            Done::Reply(_) => Err(Failure::Unknown),
        }
    }
}
/// What the connected login offers right now, as the CLI lists it. The login
/// is read from custody by the run itself, because Codex renews it.
#[async_trait::async_trait]
impl catalog::Source for CodexSubscription {
    fn credential(&self) -> &'static str {
        CODEX_SUBSCRIPTION
    }
    fn reads_custody(&self) -> bool {
        true
    }
    /// A subscription has no price list.
    async fn prices(&self) -> std::result::Result<Vec<catalog::Listed>, catalog::Unlisted> {
        Ok(vec![])
    }
    async fn account(
        &self,
        _: &Material,
    ) -> std::result::Result<Vec<catalog::Listed>, catalog::Unlisted> {
        Err(catalog::Unlisted::Unavailable)
    }
    async fn account_of(
        &self,
        tenant: Uuid,
        _: &Material,
    ) -> std::result::Result<Vec<catalog::Listed>, catalog::Unlisted> {
        let models = self.models(tenant).await.map_err(|failure| match failure {
            Failure::Credentials => catalog::Unlisted::Credentials,
            Failure::Reported(r) if r.class == Class::Credentials => catalog::Unlisted::Credentials,
            _ => catalog::Unlisted::Unavailable,
        })?;
        Ok(models
            .iter()
            .filter_map(|m| {
                Some(catalog::Listed {
                    kind: catalog::Kind::Generation,
                    model: m["model"].as_str()?.into(),
                    revision: REVISION.into(),
                    name: m["name"].as_str()?.into(),
                    structured_output: true,
                    price: None,
                })
            })
            .collect())
    }
}
#[async_trait::async_trait]
impl Adapter for CodexSubscription {
    fn catalog(&self) -> Vec<adapters::CatalogEntry> {
        self.1
            .as_ref()
            .map(|book| book.all(SOURCE))
            .unwrap_or_default()
            .into_iter()
            .filter(|entry| entry.kind == catalog::Kind::Generation && model_id(&entry.model))
            .map(|entry| adapters::CatalogEntry {
                model: entry.model,
                revision: REVISION.into(),
                catalog_revision: CATALOG.into(),
                capability: Capability::StructuredGeneration,
                allowed_parameters: vec![],
                endpoints: vec![adapters::Endpoint {
                    url: ENDPOINT.into(),
                    region: REGION.into(),
                    placement: Placement::Cloud,
                }],
            })
            .collect()
    }
    /// Applied assignments survive an empty cache after restart or a list outage.
    /// Endpoint, parameters and wire contract remain fixed; tests establish fitness.
    fn offers(&self, m: &Model) -> bool {
        Self::accepts(m)
    }
    /// Any listed model may be the Writer or the Judge. The researcher mode is
    /// offered by owner decision (EX-158): the CLI has no output-token control,
    /// so the event byte cap and schema string limits bound its answer instead.
    fn generation_modes(&self, m: &Model) -> Vec<Mode> {
        if Self::accepts(m) {
            Mode::ALL
                .into_iter()
                .chain([Mode::BoundedRecall, Mode::TaskStartChoice])
                .collect()
        } else {
            vec![]
        }
    }
    fn generation_retention(&self, m: &Model) -> Option<Retention> {
        Self::accepts(m).then_some(Retention::ProviderPolicyUnknown)
    }
    fn synthetic_probe(&self, _: &Model) -> Value {
        synthetic(Mode::Distill)
    }
    /// The subscription is flat-rate and the CLI reports no price. Each call
    /// is one bounded turn.
    fn sends(&self, m: &Model, input: &Value) -> bool {
        Self::accepts(m) && request(input).is_ok()
    }
    fn credential(&self, _: &Model) -> Option<&'static str> {
        Some(CODEX_SUBSCRIPTION)
    }
    fn flat_rate(&self, m: &Model) -> bool {
        Self::accepts(m)
    }
    /// The connected login's own model list narrows the offers.
    fn listing(&self) -> Option<&'static str> {
        Some(SOURCE)
    }
    fn renews_credential(&self, _: &Model) -> bool {
        true
    }
    async fn call(
        &self,
        p: &Permit<'_>,
        m: &Model,
        credential: Option<&Material>,
        input: &Value,
    ) -> std::result::Result<adapters::Reply, Failure> {
        if !p.internal || !self.sends(m, input) {
            return Err(Failure::Unavailable);
        }
        // Admission proved the account holds a login. The run reads the
        // current sealed copy itself, because a renewal may have replaced it.
        credential.ok_or(Failure::Credentials)?;
        let job = Job::Generate {
            model: Box::new(m.clone()),
            input: input.clone(),
        };
        match self.run(p.reference.scope.tenant_id, job).await? {
            Done::Reply(reply) => Ok(*reply),
            Done::Models(_) => Err(Failure::Unknown),
        }
    }
}
