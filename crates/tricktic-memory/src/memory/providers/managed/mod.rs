//! Service-owned CLI maintenance, ported from ADE host_tools at 48dca4c56.
//! No PATH lookup, host installers, vendor updater or owner's login homes.
use memory_protocol::{
    memory::settings::{CliPolicy, CliStatus},
    Uuid,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{path::PathBuf, sync::Arc};
mod package;
mod retention;
pub use retention::Executable;
mod probe;
mod selection;
pub(crate) use probe::CODEX_TOOLS_OFF;
mod signature;
mod source;
pub(crate) use source::valid_version;
#[cfg(test)]
mod fixtures;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use fixtures::remove_fixture_tree;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("The official release source could not be reached.")]
    Network,
    #[error("The CLI check timed out. Memory will try again within an hour.")]
    Timeout,
    /// The source refused with a rate limit; `until` is its stated reset.
    #[error("{}", rate_limited(*until))]
    RateLimited { until: Option<i64> },
    #[error("The official release package was not found.")]
    NotFound,
    #[error("The release metadata or signature could not be verified.")]
    InvalidTarget,
    #[error("The complete package failed its integrity check.")]
    Integrity,
    #[error("The release exceeds the package size limit.")]
    Limit,
    #[error("This release has no supported package for this platform.")]
    Unsupported,
    #[error("No qualified CLI version is available yet.")]
    Unqualified,
    #[error("The CLI failed Memory's version, help or disabled-tools check.")]
    Probe,
    #[error("The CLI failed Memory's authenticated structured-output check.")]
    AuthenticatedProbe,
    #[error("The managed CLI storage is unavailable.")]
    Storage,
}
type Result<T> = std::result::Result<T, Error>;
impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Self::Storage
    }
}
impl From<serde_json::Error> for Error {
    fn from(_: serde_json::Error) -> Self {
        Self::InvalidTarget
    }
}
impl From<sqlx::Error> for Error {
    fn from(_: sqlx::Error) -> Self {
        Self::Storage
    }
}
fn rate_limited(until: Option<i64>) -> String {
    match until.and_then(utc) {
        Some(t) => format!(
            "The official release source is rate limited until {t}. Memory checks again then."
        ),
        None => "The official release source is rate limited. Memory checks again later.".into(),
    }
}
/// A plain UTC minute, such as "2026-10-16 01:30 UTC".
fn utc(t: i64) -> Option<String> {
    let t = time::OffsetDateTime::from_unix_timestamp(t).ok()?;
    let format = time::macros::format_description!("[year]-[month]-[day] [hour]:[minute] UTC");
    t.format(&format).ok()
}
fn rfc3339(t: i64) -> Option<String> {
    time::OffsetDateTime::from_unix_timestamp(t)
        .ok()?
        .format(&time::format_description::well_known::Rfc3339)
        .ok()
}
/// After a rate limit, wait for the stated reset (at most six hours) and then
/// a backoff that doubles from a minute up to an hour.
const MAX_RESET: i64 = 6 * 3600;
fn backoff(attempts: u32) -> i64 {
    (60i64 << attempts.saturating_sub(1).min(6)).min(3600)
}
fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn now() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Codex,
    Claude,
}
impl Tool {
    pub fn key(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
        }
    }
    pub fn provider(self) -> &'static str {
        match self {
            Self::Codex => "codex-subscription",
            Self::Claude => "claude-subscription",
        }
    }
    pub fn from_provider(s: &str) -> Option<Self> {
        match s {
            "codex-subscription" => Some(Self::Codex),
            "claude-subscription" => Some(Self::Claude),
            _ => None,
        }
    }
}
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(in crate::memory::providers) struct State {
    #[serde(default)]
    pub policy: CliPolicy,
    pub revision: i64,
    pub checked: Option<i64>,
    pub active: Option<package::Package>,
    pub pending: Option<package::Package>,
    pub previous: Option<package::Package>,
    pub storage: Option<memory_protocol::memory::settings::CliStorage>,
    pub candidate: Option<String>,
    pub reason: Option<String>,
    pub refused: bool,
    /// Set only while the release source is rate limited.
    pub retry_at: Option<i64>,
    pub limited: u32,
    pub check_outcome: Option<String>,
}
impl State {
    /// An hourly check, an earlier one after a policy change, and a rate
    /// limit's retry only once its reset and backoff have passed.
    fn next_check(&self) -> Option<i64> {
        self.checked.map(|checked| {
            self.retry_at
                .unwrap_or(checked.saturating_add(3600))
                .min(checked.saturating_add(MAX_RESET + 3600))
        })
    }
    fn due(&self, now: i64) -> bool {
        self.checked.is_some_and(|checked| checked > now)
            || self.next_check().is_none_or(|next| now >= next)
    }
    /// Record a failed check. Returns the rate limit's History detail when
    /// this failure starts a rate-limited period.
    fn failed(&mut self, e: &Error, now: i64) -> Option<serde_json::Value> {
        self.check_outcome = Some("failed".into());
        self.reason = Some(e.to_string());
        self.refused = true;
        let Error::RateLimited { until } = e else {
            self.retry_at = None;
            self.limited = 0;
            return None;
        };
        self.limited = self.limited.saturating_add(1);
        let reset = until.unwrap_or(now).clamp(now, now + MAX_RESET);
        let retry = reset + backoff(self.limited);
        self.retry_at = Some(retry);
        (self.limited == 1).then(
            || serde_json::json!({"until": until.and_then(rfc3339), "retry_at": rfc3339(retry)}),
        )
    }
    pub fn status(&self) -> CliStatus {
        CliStatus {
            managed: true,
            storage: self.storage.clone(),
            policy: self.policy.clone(),
            revision: self.revision,
            in_use: self.active.as_ref().map(|p| p.release.version.clone()),
            last_check: self
                .checked
                .and_then(|t| time::OffsetDateTime::from_unix_timestamp(t).ok())
                .and_then(|t| {
                    t.format(&time::format_description::well_known::Rfc3339)
                        .ok()
                }),
            next_check: self.next_check().and_then(rfc3339),
            check_outcome: self.check_outcome.clone(),
            candidate: self.candidate.clone(),
            reason: self.reason.clone(),
            refused: self.refused,
        }
    }
}
#[derive(Clone)]
pub struct Manager {
    root: PathBuf,
    pool: sqlx::PgPool,
    source: Arc<dyn source::Source>,
    started: Arc<std::sync::atomic::AtomicBool>,
}
impl Manager {
    /// systemd provisions StateDirectory for hardened installs; ordinary user
    /// installs use a dedicated durable directory without changing their PATH.
    pub fn default_root() -> Result<PathBuf> {
        if let Some(state) = std::env::var_os("STATE_DIRECTORY") {
            let path = PathBuf::from(state);
            if path.is_absolute() {
                return Ok(path.join("managed-clis"));
            }
        }
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .ok_or(Error::Storage)?;
        Ok(home.join(".local/state/tricktic-memory/managed-clis"))
    }
    pub fn scratch(&self) -> PathBuf {
        self.root.join("runs")
    }
    pub fn ensure_storage(&self) -> Result<()> {
        package::private_tree(&self.root)?;
        package::private_dir(&self.scratch())
    }
    pub fn new(root: PathBuf, pool: sqlx::PgPool) -> Result<Self> {
        if !root.is_absolute() {
            return Err(Error::Storage);
        }
        Ok(Self {
            root,
            pool,
            source: Arc::new(source::Official::new()?),
            started: Default::default(),
        })
    }
    pub(in crate::memory::providers) async fn state(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        tenant: Uuid,
        tool: Tool,
        lock: bool,
    ) -> Result<State> {
        if lock {
            sqlx::query("INSERT INTO memory_managed_clis(account_id,tool,state) VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
                .bind(tenant).bind(tool.key()).bind(serde_json::to_value(State::default())?).execute(&mut **tx).await?;
        }
        let query = if lock {
            "SELECT state FROM memory_managed_clis WHERE account_id=$1 AND tool=$2 FOR UPDATE"
        } else {
            "SELECT state FROM memory_managed_clis WHERE account_id=$1 AND tool=$2"
        };
        let value: Option<serde_json::Value> = sqlx::query_scalar(query)
            .bind(tenant)
            .bind(tool.key())
            .fetch_optional(&mut **tx)
            .await?;
        value.map_or_else(|| Ok(State::default()), |v| Ok(serde_json::from_value(v)?))
    }
    pub(in crate::memory::providers) async fn save(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        tenant: Uuid,
        tool: Tool,
        state: &State,
    ) -> Result<()> {
        sqlx::query("UPDATE memory_managed_clis SET state=$3 WHERE account_id=$1 AND tool=$2")
            .bind(tenant)
            .bind(tool.key())
            .bind(serde_json::to_value(state)?)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }
    async fn record_limited(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        tenant: Uuid,
        tool: Tool,
        detail: serde_json::Value,
    ) -> Result<()> {
        sqlx::query("INSERT INTO memory_account_settings_history(account_id,actor_id,actor_kind,kind,subject,action,detail) VALUES($1,$2,'system','account',$3,'cli_check_rate_limited',$4)")
            .bind(tenant).bind(Uuid::nil()).bind(tool.provider()).bind(detail)
            .execute(&mut **tx).await?;
        Ok(())
    }
    pub async fn status(&self, tenant: Uuid, tool: Tool) -> Result<CliStatus> {
        let mut tx = self.pool.begin().await?;
        Ok(Self::state(&mut tx, tenant, tool, false).await?.status())
    }
    /// Metadata/package maintenance is independent of admitted model calls.
    /// No credential or model request is used here. Policy and qualification
    /// changes win over an in-flight check through an exact-state comparison.
    async fn check(&self, tenant: Uuid, tool: Tool) -> Result<()> {
        self.check_at(tenant, tool, false, now()).await
    }
    async fn check_at(&self, tenant: Uuid, tool: Tool, startup: bool, at: i64) -> Result<()> {
        let result = self.check_locked(tenant, tool, startup, at).await;
        // Cleanup reads committed state only, even when refresh/publication failed.
        let _ = self.cleanup(tenant, tool).await;
        result
    }
    async fn check_locked(&self, tenant: Uuid, tool: Tool, startup: bool, at: i64) -> Result<()> {
        // Invalid storage is still recorded as a failed attempt by refresh.
        let _storage = self.operation(tenant, tool).await.ok();
        let mut tx = self.pool.begin().await?;
        // A bounded transaction lease, also released on disconnect. No fence or
        // durable lease can survive a dead process and suppress future checks.
        sqlx::query("SET LOCAL idle_in_transaction_session_timeout = '11min'")
            .execute(&mut *tx)
            .await?;
        let checking: bool =
            sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended($1,73))")
                .bind(format!("maintenance:{tenant}:{}", tool.key()))
                .fetch_one(&mut *tx)
                .await?;
        if !checking {
            return Ok(());
        }
        // Compare the exact stored JSON, never a deserialized/reserialized State:
        // serde defaults added by a new release are absent from older rows.
        let before: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT state FROM memory_managed_clis WHERE account_id=$1 AND tool=$2",
        )
        .bind(tenant)
        .bind(tool.key())
        .fetch_optional(&mut *tx)
        .await?;
        let mut state: State = before
            .clone()
            .map(serde_json::from_value)
            .transpose()?
            .unwrap_or_default();
        // Restart checks immediately, but honors a source's bounded rate limit.
        if !state.due(at) && (!startup || state.retry_at.is_some()) {
            return Ok(());
        }
        state.checked = Some(at);
        state.check_outcome = Some("running".into());
        let started = serde_json::to_value(&state)?;
        // Commit attempt evidence before network I/O, using a second connection
        // while the first holds only the advisory lock. A crash stays visible.
        let published = {
            let mut connection = self.pool.acquire().await?;
            Self::publish(&mut connection, tenant, tool, &started, before.as_ref()).await?
        };
        if !published {
            return Ok(());
        }
        let began = std::time::Instant::now();
        let limited = match self.refresh_package(tenant, tool, &mut state).await {
            Ok(()) => {
                state.check_outcome = Some("completed".into());
                None
            }
            Err(e) => state.failed(&e, at.saturating_add(began.elapsed().as_secs() as i64)),
        };
        let published = Self::publish(
            &mut tx,
            tenant,
            tool,
            &serde_json::to_value(&state)?,
            Some(&started),
        )
        .await?;
        if let Some(detail) = limited.filter(|_| published) {
            Self::record_limited(&mut tx, tenant, tool, detail).await?;
        }
        tx.commit().await?;
        Ok(())
    }
    async fn publish(
        connection: &mut sqlx::PgConnection,
        tenant: Uuid,
        tool: Tool,
        state: &serde_json::Value,
        before: Option<&serde_json::Value>,
    ) -> Result<bool> {
        Ok(sqlx::query(
            "INSERT INTO memory_managed_clis(account_id,tool,state) VALUES($1,$2,$3) ON CONFLICT(account_id,tool) DO UPDATE SET state=EXCLUDED.state WHERE memory_managed_clis.state=$4",
        ).bind(tenant).bind(tool.key()).bind(state).bind(before)
            .execute(connection).await?.rows_affected() == 1)
    }
    /// One scheduler per composed process; cross-process checks publish with
    /// compare-and-swap. It only checks tools this edition/profile manages.
    pub async fn has_policy(&self, tenant: Uuid, tool: Tool) -> Result<bool> {
        // Automatic maintenance also creates state. Only an owner policy write
        // opts an explicitly configured executable into managed selection.
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM memory_managed_clis WHERE account_id=$1 AND tool=$2 AND COALESCE((state->>'revision')::bigint,0)>0)",
        )
        .bind(tenant)
        .bind(tool.key())
        .fetch_one(&self.pool)
        .await?)
    }
    pub fn start(&self, tools: Vec<(Tool, bool)>) {
        if tools.is_empty() || self.started.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return;
        }
        let manager = self.clone();
        tokio::spawn(async move {
            let mut startup = true;
            loop {
                if manager.sweep(&tools, startup, now()).await.is_err() {
                    // Never log connection details, credentials or account data.
                    eprintln!("managed CLI maintenance sweep failed; retrying within a minute");
                }
                startup = false;
                // Poll persisted due times, so an on-demand check or retry does
                // not drift by another hour behind the scheduler's last sweep.
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            }
        });
    }
    async fn sweep(&self, tools: &[(Tool, bool)], startup: bool, at: i64) -> Result<()> {
        let tenants: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM memory_facade_accounts WHERE revoked_at IS NULL ORDER BY id",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut failed = false;
        for tenant in tenants {
            for (tool, default) in tools {
                let enabled = if *default {
                    Ok(true)
                } else {
                    self.has_policy(tenant, *tool).await
                };
                match enabled {
                    Ok(true) => {
                        if self.check_at(tenant, *tool, startup, at).await.is_err() {
                            failed = true;
                        }
                    }
                    Ok(false) => {}
                    Err(_) => failed = true,
                }
            }
        }
        if failed {
            Err(Error::Storage)
        } else {
            Ok(())
        }
    }
    /// Stage on demand, with an hourly check. A row lock serializes service and
    /// worker decisions across restart; abandoned transactions publish nothing.
    async fn refresh(&self, tenant: Uuid, tool: Tool, state: &mut State) -> Result<()> {
        if !state.due(now()) {
            return Ok(());
        }
        state.checked = Some(now());
        self.refresh_package(tenant, tool, state).await?;
        state.check_outcome = Some("completed".into());
        Ok(())
    }
    async fn refresh_package(&self, tenant: Uuid, tool: Tool, state: &mut State) -> Result<()> {
        tokio::time::timeout(
            std::time::Duration::from_secs(600),
            self.refresh_package_inner(tenant, tool, state),
        )
        .await
        .map_err(|_| Error::Timeout)?
    }
    async fn refresh_package_inner(
        &self,
        tenant: Uuid,
        tool: Tool,
        state: &mut State,
    ) -> Result<()> {
        self.ensure_storage()?;
        let version = match &state.policy {
            CliPolicy::FollowLatest => None,
            CliPolicy::Stay { version } => Some(version.as_str()),
        };
        let release = self.source.resolve(tool, version).await?;
        state.retry_at = None;
        state.limited = 0;
        state.candidate = Some(release.version.clone());
        if let Some(active) = state
            .active
            .as_ref()
            .filter(|p| package::same_release(&p.release, &release))
        {
            active.verify()?;
            state.candidate = None;
            state.reason = None;
            state.refused = false;
            return Ok(());
        }
        if let Some(pending) = state
            .pending
            .as_ref()
            .filter(|p| package::same_release(&p.release, &release))
        {
            pending.verify()?;
            probe::local(
                tool,
                &pending.executable(),
                &pending.release.version,
                &self.root,
            )
            .await?;
            // A transient source failure must not permanently refuse an already
            // staged package. Keep a real authenticated qualification refusal.
            if state.reason.as_deref() != Some(Error::AuthenticatedProbe.to_string().as_str()) {
                state.refused = false;
                state.reason = Some(
                    "Waiting for a signed-in Memory request to qualify structured output.".into(),
                );
            }
            return Ok(());
        }
        let root = self.tool_root(tenant, tool)?;
        let package = if let Some(package) = package::Package::reuse(&root, &release)? {
            package
        } else {
            let bytes = self.source.download(&release).await?;
            tokio::task::spawn_blocking(move || package::Package::stage(&root, release, bytes))
                .await
                .map_err(|_| Error::Storage)??
        };
        // Persist the verified identity even when local capability probing fails.
        state.pending = Some(package.clone());
        probe::local(
            tool,
            &package.executable(),
            &package.release.version,
            &self.root,
        )
        .await?;
        state.pending = Some(package);
        state.refused = false;
        state.reason =
            Some("Waiting for a signed-in Memory request to qualify structured output.".into());
        Ok(())
    }
}
