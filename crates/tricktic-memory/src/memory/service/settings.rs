//! EX-30: the owner's settings site, served on its own listener.
//!
//! A browser signs in with the account owner's password and holds a session
//! cookie. That session is a separate credential class: it lives in its own
//! tables, is read only from the cookie and is accepted only by this router.
//! The agent and ADE router in the parent module never mounts these routes and
//! never reads a cookie; this router never reads a bearer credential.
//!
//! EX-36: the same router serves the built pages (`settings_site`) and, for
//! a signed-in owner, the account settings API (EX-31).
//!
//! EX-38: the signed-in owner also reaches the memory screens' API
//! (`memory`), and the same pages can be shown inside the ADE's Memory window
//! under `/embed/`, signed in by a one-time ticket instead of the password
//! (`embed`). The two sign-ins never mix: a path under `/embed/` reads only
//! the embed cookie, every other path only the owner's.
mod address;
mod embed;
mod first_run;
#[cfg(test)]
mod first_run_tests;
mod memory;
mod tls;

pub use address::preset as preset_address;
pub(super) use embed::ticket as embed_ticket;
pub use embed::EMBED_VERSION;
pub use first_run::{first_run, FirstRun};
pub(super) use first_run::{record_install_report, redeem_install_code};

use super::{error::Failure, settings_site, Authority};
use argon2::{
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Algorithm, Argon2, Params, Version,
};
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, OriginalUri, Request, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{any, get, post, put},
    Extension, Json, Router,
};
use memory_protocol::{
    memory::{settings::PREFIX, Dispatch, Fence, Scope, ADAPTER_VERSION},
    Uuid,
};
use rand::RngCore;
use serde::Deserialize;
use serde_json::json;
use sqlx::PgPool;
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

/// 8191 is the memory database's port on memory-host, so the site takes 8192.
pub const DEFAULT_LISTEN: &str = "127.0.0.1:8192";
const SESSION_SECONDS: i64 = 12 * 60 * 60;
const IDLE_SECONDS: i64 = 2 * 60 * 60;
const MAX_FAILURES: i32 = 5;
const FAILURE_WINDOW_SECONDS: i64 = 15 * 60;
const LOCK_SECONDS: i64 = 15 * 60;
const SETUP_CODE_SECONDS: i64 = 30 * 60;
const SETUP_ATTEMPTS_PER_MINUTE: u32 = 10;
const MIN_PASSWORD_CHARS: usize = 12;
const MAX_PASSWORD_BYTES: usize = 1024;
const COOKIE: &str = "tm-settings";
const SECURE_COOKIE: &str = "__Host-tm-settings";
const CODE_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
/// Everything the browser calls. The sign-in routes are named below; every
/// other path under it is the account settings API.
const API: &str = "/api/settings/v1";
/// The same site as the ADE's Memory window frames it. Only paths under it
/// may be framed, and only they read the embed session.
const EMBED: &str = "/embed";

/// One address the owner's browser may use for the site.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Origin {
    /// Exactly what a browser sends in `Origin`, such as `http://127.0.0.1:8192`.
    text: String,
    /// Exactly what a browser sends in `Host`.
    authority: String,
    secure: bool,
}

#[derive(Clone, Debug)]
pub struct SettingsConfig {
    pub listen: SocketAddr,
    origins: Vec<Origin>,
    /// Page origins allowed to frame the pages under `/embed/` (the ADE's
    /// address). Empty: the pages cannot be framed and `/embed/` is not served.
    embed_origins: Vec<Origin>,
    /// EX-39: where a coding agent on this computer reaches the agent API;
    /// the first-run guide puts it in the install step it shows.
    agent_url: String,
    /// EX-39: the interface an owner-installed certificate is served on, and
    /// where it is kept when not the default folder.
    tls_bind: IpAddr,
    tls_directory: Option<PathBuf>,
}

impl SettingsConfig {
    /// `TRICKTIC_MEMORY_SETTINGS=on` turns the site on; unset or `off` keeps
    /// it off. Address and origins have loopback defaults.
    pub fn from_env() -> anyhow::Result<Option<Self>> {
        match std::env::var("TRICKTIC_MEMORY_SETTINGS").as_deref() {
            Err(_) | Ok("" | "off") => Ok(None),
            Ok("on") => Self::new(
                std::env::var("TRICKTIC_MEMORY_SETTINGS_LISTEN")
                    .ok()
                    .as_deref(),
                std::env::var("TRICKTIC_MEMORY_SETTINGS_ORIGIN")
                    .ok()
                    .as_deref(),
            )?
            .with_embed_origins(
                std::env::var("TRICKTIC_MEMORY_SETTINGS_EMBED_ORIGINS")
                    .ok()
                    .as_deref(),
            )
            .map(Some),
            Ok(_) => anyhow::bail!("settings site configuration must be on or off"),
        }
    }

    /// Plain HTTP is admitted only for loopback names. Any other reach, such as
    /// a Tailscale name, must be listed as an explicit HTTPS origin.
    pub fn new(listen: Option<&str>, origins: Option<&str>) -> anyhow::Result<Self> {
        let listen: SocketAddr = listen
            .unwrap_or(DEFAULT_LISTEN)
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid settings listen configuration"))?;
        let origins = match origins.map(str::trim).filter(|v| !v.is_empty()) {
            Some(list) => list
                .split(',')
                .map(|origin| Origin::parse(origin.trim()))
                .collect::<anyhow::Result<Vec<_>>>()?,
            None if listen.ip().is_loopback() => vec![
                Origin::parse(&format!("http://{listen}"))?,
                Origin::parse(&format!("http://localhost:{}", listen.port()))?,
            ],
            None => anyhow::bail!("a settings address off loopback needs an explicit HTTPS origin"),
        };
        if !listen.ip().is_loopback() && origins.iter().any(|origin| !origin.secure) {
            anyhow::bail!("a settings address off loopback admits only HTTPS origins");
        }
        Ok(Self {
            listen,
            origins,
            embed_origins: Vec::new(),
            agent_url: "http://127.0.0.1:8190".into(),
            tls_bind: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            tls_directory: None,
        })
    }

    /// EX-39: the agent API's own listen address, as agents on this computer
    /// reach it.
    pub fn with_agent_listen(mut self, listen: SocketAddr) -> Self {
        self.agent_url = if listen.ip().is_loopback() {
            format!("http://{listen}")
        } else {
            format!("http://127.0.0.1:{}", listen.port())
        };
        self
    }

    pub fn agent_url(&self) -> &str {
        &self.agent_url
    }

    /// The first address a browser may use, for the line an installer prints.
    pub fn first_address(&self) -> &str {
        self.origins
            .first()
            .map(|origin| origin.text.as_str())
            .unwrap_or_default()
    }

    /// EX-39: serve an owner-installed certificate on this interface only and
    /// keep it in this folder. Tests and the journey fixture stay on loopback.
    pub fn with_certificate_home(mut self, bind: IpAddr, directory: PathBuf) -> Self {
        self.tls_bind = bind;
        self.tls_directory = Some(directory);
        self
    }

    /// EX-38: the ADE addresses that may show the pages in a frame, comma
    /// separated. Each is HTTPS, or plain HTTP on a loopback name. None: off.
    pub fn with_embed_origins(mut self, origins: Option<&str>) -> anyhow::Result<Self> {
        self.embed_origins = match origins.map(str::trim).filter(|v| !v.is_empty()) {
            Some(list) => list
                .split(',')
                .map(|origin| Origin::parse(origin.trim()))
                .collect::<anyhow::Result<Vec<_>>>()?,
            None => Vec::new(),
        };
        if self
            .embed_origins
            .iter()
            .any(|embed| self.origins.contains(embed))
        {
            anyhow::bail!("the settings site cannot be embedded in itself");
        }
        Ok(self)
    }
}

impl Origin {
    fn parse(value: &str) -> anyhow::Result<Self> {
        let invalid = || anyhow::anyhow!("invalid settings origin configuration");
        let url = reqwest::Url::parse(value).map_err(|_| invalid())?;
        let host = url.host_str().ok_or_else(invalid)?;
        if !matches!(url.scheme(), "http" | "https")
            || url.path() != "/"
            || url.query().is_some()
            || url.fragment().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(invalid());
        }
        let secure = url.scheme() == "https";
        let loopback = host == "localhost"
            || host
                .trim_matches(|c| c == '[' || c == ']')
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback());
        if !secure && !loopback {
            anyhow::bail!("a settings origin off loopback must be HTTPS");
        }
        let text = url.origin().ascii_serialization();
        let authority = text
            .split_once("://")
            .map(|(_, authority)| authority.to_owned())
            .ok_or_else(invalid)?;
        Ok(Self {
            text,
            authority,
            secure,
        })
    }
}

/// The address a request arrived on, set by the guard for the handlers.
#[derive(Clone, Copy)]
struct Site {
    secure: bool,
}

/// The signed-in account owner. A session resolves to exactly one account.
#[derive(Clone, Debug)]
pub struct SettingsOwner {
    pub session_id: Uuid,
    pub account_id: Uuid,
    pub owner: String,
    pub expires_at: i64,
}

/// Who a request on this listener runs for: the owner who signed in with the
/// password, or the ADE window a ticket signed in.
#[derive(Clone, Debug)]
struct Signed {
    account_id: Uuid,
    owner: String,
    expires_at: i64,
    /// An embedded session uses only this actor's own owner grants: the
    /// standing of the ADE credential that bought its ticket, never more.
    actor: Option<Uuid>,
}

#[derive(Clone)]
pub struct Settings {
    /// Runs the account settings API for the signed-in owner.
    authority: Authority,
    pool: PgPool,
    config: Arc<SettingsConfig>,
    /// The content policy for pages under `/embed/`; none when embedding is off.
    embed_policy: Option<HeaderValue>,
    embed_attempts: Arc<Mutex<(Instant, u32)>>,
    /// Password checks take turns, so guesses cannot race past the lockout or
    /// run several memory-hard hashes at once.
    password_turn: Arc<tokio::sync::Mutex<()>>,
    setup_attempts: Arc<Mutex<(Instant, u32)>>,
    /// EX-39: the addresses and certificate the owner added in the site.
    address: Arc<address::Address>,
}

impl Authority {
    pub fn settings(&self, config: SettingsConfig) -> Settings {
        let framers: Vec<&str> = config
            .embed_origins
            .iter()
            .map(|origin| origin.text.as_str())
            .collect();
        Settings {
            authority: self.clone(),
            pool: self.pool.clone(),
            embed_policy: settings_site::framed_by(&framers),
            embed_attempts: Arc::new(Mutex::new((Instant::now(), 0))),
            address: Arc::new(address::Address::new(&config)),
            config: Arc::new(config),
            password_turn: Arc::default(),
            setup_attempts: Arc::new(Mutex::new((Instant::now(), 0))),
        }
    }
}

impl Settings {
    /// The whole settings site: sign-in, the account settings API behind
    /// [`Settings::owner`], and the built pages for every other address.
    /// Nothing in this router accepts a bearer credential.
    pub fn router(self) -> Router {
        Router::new()
            .route("/api/settings/v1/session", get(session))
            .route("/api/settings/v1/account", get(account))
            .route("/api/settings/v1/setup", post(setup))
            .route("/api/settings/v1/sign-in", post(sign_in))
            .route("/api/settings/v1/sign-out", post(sign_out))
            .route("/api/settings/v1/password", post(change_password))
            .route("/api/settings/v1/first-run/check", get(first_run::check))
            .route("/api/settings/v1/first-run", get(first_run::state))
            .route(
                "/api/settings/v1/first-run/database",
                post(first_run::update_database),
            )
            .route(
                "/api/settings/v1/first-run/address",
                // A certificate chain and its key are larger than any other body here.
                put(address::change).layer(DefaultBodyLimit::max(64 * 1024)),
            )
            .route(
                "/api/settings/v1/first-run/agent",
                post(first_run::new_install),
            )
            .route("/api/settings/v1/first-run/finish", post(first_run::finish))
            .route("/api/settings/v1/{*path}", any(account_settings))
            .route("/embed/api/settings/v1/session", get(embed::session))
            .route("/embed/api/settings/v1/embed/session", post(embed::redeem))
            .route("/embed/api/settings/v1/sign-out", post(embed::sign_out))
            .route("/embed/api/settings/v1/{*path}", any(account_settings))
            .merge(memory::routes())
            .fallback(files)
            .layer(DefaultBodyLimit::max(16 * 1024))
            .layer(middleware::from_fn_with_state(self.clone(), guard))
            .with_state(self)
    }

    /// EX-39: applies the address the owner chose in the site (an added HTTPS
    /// address, or their certificate served on its own ports). Called once at
    /// start with this site's router and the agent API's.
    pub async fn open_address(&self, site: Router, agents: Router) {
        self.address.open(&self.pool, site, agents).await;
    }

    /// Resolves the session cookie to the account owner, or refuses.
    pub async fn owner(&self, headers: &HeaderMap) -> Result<SettingsOwner, Response> {
        let token = session_token(headers).ok_or_else(sign_in_required)?;
        let row: Option<(Uuid, Uuid, String, i64)> = sqlx::query_as(
            "UPDATE memory_settings_sessions s SET last_seen_at=clock_timestamp() \
             FROM memory_settings_owners o JOIN memory_facade_accounts a ON a.id=o.account_id \
             WHERE s.token_hash=$1 AND s.revoked_at IS NULL AND s.expires_at>clock_timestamp() \
             AND s.last_seen_at>clock_timestamp()-make_interval(secs=>$2::double precision) \
             AND o.account_id=s.account_id AND o.password_revision=s.password_revision \
             AND a.revoked_at IS NULL \
             RETURNING s.id,s.account_id,a.upstream_owner_id,extract(epoch FROM s.expires_at)::bigint",
        )
        .bind(crate::auth::hash_settings_secret("session", token))
        .bind(IDLE_SECONDS)
        .fetch_optional(&self.pool)
        .await
        .map_err(|_| unavailable())?;
        let (session_id, account_id, owner, expires_at) = row.ok_or_else(sign_in_required)?;
        Ok(SettingsOwner {
            session_id,
            account_id,
            owner,
            expires_at,
        })
    }

    /// Who this request runs for. The path decides which sign-in is read, so
    /// a framed page can never act with the owner's password session.
    async fn signed(&self, uri: &Uri, headers: &HeaderMap) -> Result<Signed, Response> {
        if embedded(uri.path()) {
            return embed::signed(self, headers).await;
        }
        let owner = self.owner(headers).await?;
        Ok(Signed {
            account_id: owner.account_id,
            owner: owner.owner,
            expires_at: owner.expires_at,
            actor: None,
        })
    }

    /// The grant that may manage the account's models: an owner grant on its
    /// global memory, not read-only. For an embedded session, only the ADE
    /// actor's own.
    async fn models_grant(&self, signed: &Signed) -> Result<Option<Uuid>, Response> {
        sqlx::query_scalar(
            "SELECT g.id FROM memory_facade_grants g JOIN memory_facade_bindings b ON b.id=g.binding_id \
             WHERE b.account_id=$1 AND b.scope_type='global_user' AND b.revoked_at IS NULL \
             AND g.actor_kind='owner' AND g.revoked_at IS NULL AND g.expires_at>clock_timestamp() \
             AND NOT g.read_only AND 'memory.manage_models'=ANY(g.capabilities) \
             AND ($2::uuid IS NULL OR g.actor_id=$2) \
             ORDER BY g.expires_at DESC,g.id LIMIT 1",
        )
        .bind(signed.account_id)
        .bind(signed.actor)
        .fetch_optional(&self.pool)
        .await
        .map_err(|_| unavailable())
    }

    /// The standing for the account settings API, loaded with every grant,
    /// binding and store check. It is chosen here from the session; the browser
    /// never holds, names or sees it, and it reaches no route but that API.
    async fn owner_principal(&self, signed: &Signed) -> Result<(Scope, Fence), Response> {
        let grant = self.models_grant(signed).await?.ok_or_else(|| {
            if signed.actor.is_some() {
                Failure::denied().into_response()
            } else {
                refusal(StatusCode::CONFLICT, "account_not_ready")
            }
        })?;
        self.authority
            .grant_principal(grant)
            .await
            .map_err(IntoResponse::into_response)
    }

    /// One counted password attempt. A locked account is refused before the
    /// password is looked at, so the right password does not end a lockout.
    async fn check_password(
        &self,
        account: Option<Uuid>,
        password: String,
    ) -> Result<(Uuid, i64), Response> {
        let _turn = self.password_turn.lock().await;
        let rows: Vec<(Uuid, String, i64, Option<i64>)> = sqlx::query_as(
            "SELECT o.account_id,o.password_hash,o.password_revision,\
             CASE WHEN o.locked_until>clock_timestamp() \
             THEN ceil(extract(epoch FROM o.locked_until-clock_timestamp()))::bigint END \
             FROM memory_settings_owners o JOIN memory_facade_accounts a ON a.id=o.account_id \
             WHERE a.revoked_at IS NULL AND ($1::uuid IS NULL OR o.account_id=$1) LIMIT 2",
        )
        .bind(account)
        .fetch_all(&self.pool)
        .await
        .map_err(|_| unavailable())?;
        // No account, or no way to tell which one: spend the same work and
        // answer exactly as for a wrong password.
        let [(account_id, hash, revision, locked)] = rows.as_slice() else {
            verify(password, dummy_hash().to_owned()).await;
            return Err(invalid_credentials());
        };
        if let Some(seconds) = locked {
            return Err(locked_out(*seconds));
        }
        if verify(password, hash.clone()).await {
            sqlx::query("UPDATE memory_settings_owners SET failed_attempts=0,failed_since=NULL,locked_until=NULL WHERE account_id=$1 AND failed_attempts>0")
                .bind(account_id)
                .execute(&self.pool)
                .await
                .map_err(|_| unavailable())?;
            return Ok((*account_id, *revision));
        }
        sqlx::query(
            "UPDATE memory_settings_owners o SET failed_attempts=n.attempts,failed_since=n.since,\
             locked_until=CASE WHEN n.attempts>=$3 \
             THEN clock_timestamp()+make_interval(secs=>$4::double precision) ELSE o.locked_until END \
             FROM (SELECT account_id,\
             CASE WHEN failed_since>clock_timestamp()-make_interval(secs=>$2::double precision) \
             THEN failed_attempts+1 ELSE 1 END AS attempts,\
             CASE WHEN failed_since>clock_timestamp()-make_interval(secs=>$2::double precision) \
             THEN failed_since ELSE clock_timestamp() END AS since \
             FROM memory_settings_owners WHERE account_id=$1) n WHERE o.account_id=n.account_id",
        )
        .bind(account_id)
        .bind(FAILURE_WINDOW_SECONDS)
        .bind(MAX_FAILURES)
        .bind(LOCK_SECONDS)
        .execute(&self.pool)
        .await
        .map_err(|_| unavailable())?;
        Err(invalid_credentials())
    }

    async fn start_session(
        &self,
        account_id: Uuid,
        revision: i64,
        site: Site,
    ) -> Result<Response, Response> {
        let mut secret = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut secret);
        let token = hex::encode(secret);
        sqlx::query("DELETE FROM memory_settings_sessions WHERE account_id=$1 AND (revoked_at IS NOT NULL OR expires_at<clock_timestamp())")
            .bind(account_id)
            .execute(&self.pool)
            .await
            .map_err(|_| unavailable())?;
        // The revision check refuses a session for a password that changed
        // between the check and now.
        let row: Option<(String, i64)> = sqlx::query_as(
            "INSERT INTO memory_settings_sessions(id,account_id,token_hash,password_revision,expires_at) \
             SELECT $1,o.account_id,$3,o.password_revision,clock_timestamp()+make_interval(secs=>$5::double precision) \
             FROM memory_settings_owners o JOIN memory_facade_accounts a ON a.id=o.account_id \
             WHERE o.account_id=$2 AND o.password_revision=$4 AND a.revoked_at IS NULL \
             RETURNING (SELECT upstream_owner_id FROM memory_facade_accounts WHERE id=$2),extract(epoch FROM expires_at)::bigint",
        )
        .bind(Uuid::new_v4())
        .bind(account_id)
        .bind(crate::auth::hash_settings_secret("session", &token))
        .bind(revision)
        .bind(SESSION_SECONDS)
        .fetch_optional(&self.pool)
        .await
        .map_err(|_| unavailable())?;
        let (owner, expires_at) = row.ok_or_else(invalid_credentials)?;
        let cookie = format!(
            "{}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={SESSION_SECONDS}{}",
            cookie_name(site),
            if site.secure { "; Secure" } else { "" }
        );
        let mut response = Json(json!({
            "signed_in": true,
            "account_id": account_id,
            "owner": owner,
            "expires_at": expires_at,
        }))
        .into_response();
        response.headers_mut().insert(
            header::SET_COOKIE,
            HeaderValue::from_str(&cookie).map_err(|_| unavailable())?,
        );
        Ok(response)
    }

    fn setup_attempt_allowed(&self) -> bool {
        let mut window = self
            .setup_attempts
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if window.0.elapsed() >= Duration::from_secs(60) {
            *window = (Instant::now(), 0);
        }
        window.1 += 1;
        window.1 <= SETUP_ATTEMPTS_PER_MINUTE
    }
}

/// A setup code as printed once for the installing agent to pass on.
pub struct SetupCode {
    pub account_id: Uuid,
    pub code: String,
    pub expires_in_minutes: i64,
}

/// Issues the one-time code that sets an account's first password. With
/// `reset` it first removes the current password and every session: that is
/// sign-in recovery, and it needs this command, never the site.
pub async fn issue_setup_code(
    pool: &PgPool,
    account: Option<Uuid>,
    reset: bool,
) -> anyhow::Result<SetupCode> {
    let mut tx = pool.begin().await?;
    let accounts: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM memory_facade_accounts WHERE revoked_at IS NULL AND ($1::uuid IS NULL OR id=$1) ORDER BY id LIMIT 2 FOR UPDATE",
    )
    .bind(account)
    .fetch_all(&mut *tx)
    .await?;
    let [account_id] = accounts.as_slice() else {
        anyhow::bail!(if accounts.is_empty() {
            "no such memory account"
        } else {
            "several memory accounts exist; name one with --account"
        });
    };
    let removed = if reset {
        sqlx::query("DELETE FROM memory_settings_owners WHERE account_id=$1")
            .bind(account_id)
            .execute(&mut *tx)
            .await?
            .rows_affected()
    } else {
        0
    };
    let has_password: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM memory_settings_owners WHERE account_id=$1)",
    )
    .bind(account_id)
    .fetch_one(&mut *tx)
    .await?;
    if has_password {
        anyhow::bail!(
            "this account already has a password; --reset removes it and signs every session out"
        );
    }
    // Only the newest code is usable.
    sqlx::query("UPDATE memory_settings_setup_codes SET used_at=clock_timestamp() WHERE account_id=$1 AND used_at IS NULL")
        .bind(account_id)
        .execute(&mut *tx)
        .await?;
    let mut secret = [0u8; 25];
    rand::rngs::OsRng.fill_bytes(&mut secret);
    let code = secret
        .chunks(5)
        .map(|group| {
            group
                .iter()
                .map(|byte| CODE_ALPHABET[usize::from(byte & 31)] as char)
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("-");
    sqlx::query("INSERT INTO memory_settings_setup_codes(id,account_id,code_hash,expires_at) VALUES($1,$2,$3,clock_timestamp()+make_interval(secs=>$4::double precision))")
        .bind(Uuid::new_v4())
        .bind(account_id)
        .bind(setup_code_hash(&code))
        .bind(SETUP_CODE_SECONDS)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    if removed > 0 {
        tracing::warn!(account = %account_id, "settings password reset by operator command");
    }
    Ok(SetupCode {
        account_id: *account_id,
        code,
        expires_in_minutes: SETUP_CODE_SECONDS / 60,
    })
}

/// Codes are typed by hand: case, spaces and dashes do not matter.
fn setup_code_hash(code: &str) -> String {
    let normal: String = code
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    crate::auth::hash_settings_secret("setup-code", &normal)
}

fn cookie_name(site: Site) -> &'static str {
    if site.secure {
        SECURE_COOKIE
    } else {
        COOKIE
    }
}

fn session_token(headers: &HeaderMap) -> Option<&str> {
    cookie_token(headers, &[SECURE_COOKIE, COOKIE])
}

/// The value of the first of these cookies, when it has a token's form.
fn cookie_token<'a>(headers: &'a HeaderMap, names: &[&str]) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| names.contains(name))
        .map(|(_, token)| token)
        .filter(|token| token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn hasher() -> Argon2<'static> {
    // Argon2id at the OWASP minimum (19 MiB, 2 passes). Tests use the smallest
    // cost so the suite stays fast; the stored format is the same.
    let params = if cfg!(test) {
        Params::new(64, 1, 1, None)
    } else {
        Params::new(19 * 1024, 2, 1, None)
    };
    Argon2::new(
        Algorithm::Argon2id,
        Version::V0x13,
        params.expect("fixed Argon2 parameters"),
    )
}

fn hash_blocking(password: &str) -> Option<String> {
    let mut salt = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut salt);
    let salt = SaltString::encode_b64(&salt).ok()?;
    hasher()
        .hash_password(password.as_bytes(), &salt)
        .ok()
        .map(|hash| hash.to_string())
}

async fn hash(password: String) -> Result<String, Response> {
    tokio::task::spawn_blocking(move || hash_blocking(&password))
        .await
        .ok()
        .flatten()
        .ok_or_else(unavailable)
}

async fn verify(password: String, hash: String) -> bool {
    tokio::task::spawn_blocking(move || {
        PasswordHash::new(&hash).is_ok_and(|parsed| {
            hasher()
                .verify_password(password.as_bytes(), &parsed)
                .is_ok()
        })
    })
    .await
    .unwrap_or(false)
}

fn dummy_hash() -> &'static str {
    static HASH: OnceLock<String> = OnceLock::new();
    HASH.get_or_init(|| hash_blocking(&Uuid::new_v4().to_string()).unwrap_or_default())
}

fn acceptable_password(password: &str) -> bool {
    password.chars().count() >= MIN_PASSWORD_CHARS && password.len() <= MAX_PASSWORD_BYTES
}

fn refusal(status: StatusCode, code: &'static str) -> Response {
    Failure::new(status, code).into_response()
}
fn unavailable() -> Response {
    Failure::unavailable().into_response()
}
fn sign_in_required() -> Response {
    refusal(StatusCode::UNAUTHORIZED, "sign_in_required")
}
fn invalid_credentials() -> Response {
    refusal(StatusCode::UNAUTHORIZED, "invalid_credentials")
}
fn weak_password() -> Response {
    refusal(StatusCode::BAD_REQUEST, "password_not_acceptable")
}
fn locked_out(seconds: i64) -> Response {
    let mut response = refusal(StatusCode::TOO_MANY_REQUESTS, "too_many_attempts");
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from(seconds.max(1)));
    response
}

/// Every request: the Host must be one of the configured addresses (a page on
/// another name cannot reach the site through DNS tricks), and a request that
/// changes state must carry that same address as its Origin, so another site
/// cannot submit it. Every response gets the content policy and cache rules.
async fn guard(State(site): State<Settings>, mut request: Request, next: Next) -> Response {
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .or_else(|| request.uri().authority().map(|a| a.as_str()))
        .map(str::to_ascii_lowercase);
    let origin = site
        .config
        .origins
        .iter()
        .find(|origin| host.as_deref() == Some(origin.authority.as_str()))
        .cloned()
        .or_else(|| host.as_deref().and_then(|host| site.address.admits(host)));
    let embed = embedded(request.uri().path());
    let api = request
        .uri()
        .path()
        .strip_prefix(EMBED)
        .filter(|_| embed)
        .unwrap_or(request.uri().path())
        .starts_with("/api/");
    let safe = matches!(*request.method(), Method::GET | Method::HEAD);
    let allowed = origin.as_ref().filter(|origin| {
        let headers = request.headers();
        safe || (headers.get(header::ORIGIN).and_then(|v| v.to_str().ok())
            == Some(origin.text.as_str())
            && headers
                .get("sec-fetch-site")
                .is_none_or(|v| v == "same-origin"))
    });
    let mut response = match allowed.map(|origin| origin.secure) {
        // Embedding is off: nothing under `/embed/` exists.
        Some(_) if embed && site.embed_policy.is_none() => {
            refusal(StatusCode::NOT_FOUND, "embed_disabled")
        }
        Some(secure) => {
            request.extensions_mut().insert(Site { secure });
            next.run(request).await
        }
        None => refusal(StatusCode::FORBIDDEN, "origin_denied"),
    };
    // One content policy for pages and API (`apps/settings/security-headers.json`).
    settings_site::secure(&mut response);
    let headers = response.headers_mut();
    // Only an answer under `/embed/` may be framed, and only by a configured
    // ADE address. Everything else keeps `frame-ancestors 'none'`.
    if let Some(policy) = site.embed_policy.as_ref().filter(|_| embed) {
        headers.insert(header::CONTENT_SECURITY_POLICY, policy.clone());
        headers.remove(header::X_FRAME_OPTIONS);
    }
    for name in ["cross-origin-opener-policy", "cross-origin-resource-policy"] {
        headers.insert(
            header::HeaderName::from_static(name),
            HeaderValue::from_static("same-origin"),
        );
    }
    // A file sets its own caching; nothing from the API is ever stored.
    if api || !headers.contains_key(header::CACHE_CONTROL) {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}

/// The account settings API (EX-31) for the signed-in owner: the same routes,
/// replies and refusals as `/api/memory/v1/settings/account`, reached with the
/// session instead of a bearer credential.
async fn account_settings(
    State(site): State<Settings>,
    OriginalUri(uri): OriginalUri,
    method: Method,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, Response> {
    let signed = site.signed(&uri, &headers).await?;
    let invalid = || Failure::invalid().into_response();
    let path = site_path(&uri).strip_prefix(API).ok_or_else(invalid)?;
    // Passwords belong to the owner's own sign-in; a framed page has none of it.
    if signed.actor.is_some() && matches!(path, "/setup" | "/sign-in" | "/password" | "/account") {
        return Err(refusal(StatusCode::NOT_FOUND, "not_found"));
    }
    let body = if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes).map_err(|_| invalid())?
    };
    let text = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    let (scope, fence) = site.owner_principal(&signed).await?;
    let reply = site
        .authority
        .execute(Dispatch {
            contract_version: ADAPTER_VERSION.into(),
            request_id: Uuid::new_v4(),
            scope,
            fence,
            method: method.to_string(),
            path: format!("{PREFIX}{path}"),
            query: uri.query().map(str::to_owned),
            body,
            idempotency_key: text("idempotency-key"),
            expected_revision: text("if-match"),
            stream_cursor: None,
        })
        .await
        .map_err(IntoResponse::into_response)?;
    let status = StatusCode::from_u16(reply.status).map_err(|_| unavailable())?;
    let mut response = (status, Json(reply.body)).into_response();
    if let Some(seconds) = reply.retry_after_seconds {
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from(seconds));
    }
    Ok(response)
}

fn embedded(path: &str) -> bool {
    path == EMBED || path.starts_with("/embed/")
}

/// The path as the owner's own site names it: without the `/embed` in front.
fn site_path(uri: &Uri) -> &str {
    let path = uri.path();
    path.strip_prefix(EMBED)
        .filter(|rest| rest.starts_with('/') && embedded(path))
        .unwrap_or(path)
}

/// The built pages. Under `/embed/` they are the same files; `/embed` with no
/// slash is not a page, because the page's relative addresses would leave it.
async fn files(method: Method, uri: Uri) -> Response {
    let inner = site_path(&uri)
        .parse::<Uri>()
        .unwrap_or_else(|_| Uri::from_static("/-"));
    settings_site::serve(method, inner).await
}

/// What the page needs before sign-in. Never a refusal.
async fn session(State(site): State<Settings>, headers: HeaderMap) -> Result<Response, Response> {
    if let Ok(owner) = site.owner(&headers).await {
        return Ok(owner_view(&owner));
    }
    let any_password: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM memory_settings_owners o JOIN memory_facade_accounts a ON a.id=o.account_id WHERE a.revoked_at IS NULL)",
    )
    .fetch_one(&site.pool)
    .await
    .map_err(|_| unavailable())?;
    Ok(Json(json!({"signed_in": false, "setup_required": !any_password})).into_response())
}

async fn account(State(site): State<Settings>, headers: HeaderMap) -> Result<Response, Response> {
    Ok(owner_view(&site.owner(&headers).await?))
}

fn owner_view(owner: &SettingsOwner) -> Response {
    Json(json!({
        "signed_in": true,
        "account_id": owner.account_id,
        "owner": owner.owner,
        "expires_at": owner.expires_at,
    }))
    .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Setup {
    code: String,
    password: String,
}

/// Sets the first password. Every refusal looks the same, and an account that
/// already has a password is always refused, with or without a valid code.
async fn setup(
    State(site): State<Settings>,
    Extension(address): Extension<Site>,
    Json(body): Json<Setup>,
) -> Result<Response, Response> {
    let refused = || refusal(StatusCode::FORBIDDEN, "setup_refused");
    if !site.setup_attempt_allowed() {
        return Err(locked_out(60));
    }
    if body.code.len() > 128 {
        return Err(refused());
    }
    let code_hash = setup_code_hash(&body.code);
    const USABLE: &str = "c.code_hash=$1 AND c.used_at IS NULL AND c.expires_at>clock_timestamp() AND a.id=c.account_id AND a.revoked_at IS NULL AND NOT EXISTS(SELECT 1 FROM memory_settings_owners o WHERE o.account_id=c.account_id)";
    // Check the code before the password, and before any hashing work.
    let usable: bool = sqlx::query_scalar(&format!(
        "SELECT EXISTS(SELECT 1 FROM memory_settings_setup_codes c,memory_facade_accounts a WHERE {USABLE})"
    ))
    .bind(&code_hash)
    .fetch_one(&site.pool)
    .await
    .map_err(|_| unavailable())?;
    if !usable {
        return Err(refused());
    }
    if !acceptable_password(&body.password) {
        return Err(weak_password());
    }
    let password_hash = hash(body.password).await?;
    let mut tx = site.pool.begin().await.map_err(|_| unavailable())?;
    let account_id: Uuid = sqlx::query_scalar(&format!(
        "UPDATE memory_settings_setup_codes c SET used_at=clock_timestamp() FROM memory_facade_accounts a WHERE {USABLE} RETURNING c.account_id"
    ))
    .bind(&code_hash)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|_| unavailable())?
    .ok_or_else(refused)?;
    let created = sqlx::query("INSERT INTO memory_settings_owners(account_id,password_hash) VALUES($1,$2) ON CONFLICT DO NOTHING")
        .bind(account_id)
        .bind(password_hash)
        .execute(&mut *tx)
        .await
        .map_err(|_| unavailable())?
        .rows_affected();
    if created != 1 {
        return Err(refused());
    }
    tx.commit().await.map_err(|_| unavailable())?;
    tracing::info!(account = %account_id, "settings password set with a setup code");
    site.start_session(account_id, 1, address).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignIn {
    password: String,
    /// Needed only when several accounts on this service have a password.
    account: Option<Uuid>,
}

async fn sign_in(
    State(site): State<Settings>,
    Extension(address): Extension<Site>,
    Json(body): Json<SignIn>,
) -> Result<Response, Response> {
    if body.password.len() > MAX_PASSWORD_BYTES {
        return Err(invalid_credentials());
    }
    let (account_id, revision) = site.check_password(body.account, body.password).await?;
    site.start_session(account_id, revision, address).await
}

async fn sign_out(
    State(site): State<Settings>,
    Extension(address): Extension<Site>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    if let Some(token) = session_token(&headers) {
        sqlx::query("UPDATE memory_settings_sessions SET revoked_at=clock_timestamp() WHERE token_hash=$1 AND revoked_at IS NULL")
            .bind(crate::auth::hash_settings_secret("session", token))
            .execute(&site.pool)
            .await
            .map_err(|_| unavailable())?;
    }
    let cookie = format!(
        "{}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0{}",
        cookie_name(address),
        if address.secure { "; Secure" } else { "" }
    );
    let mut response = StatusCode::NO_CONTENT.into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&cookie).map_err(|_| unavailable())?,
    );
    Ok(response)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangePassword {
    current_password: String,
    new_password: String,
}

/// Needs the session and the current password. Every session of the account
/// ends, and the caller gets a new one.
async fn change_password(
    State(site): State<Settings>,
    Extension(address): Extension<Site>,
    headers: HeaderMap,
    Json(body): Json<ChangePassword>,
) -> Result<Response, Response> {
    let owner = site.owner(&headers).await?;
    if !acceptable_password(&body.new_password) {
        return Err(weak_password());
    }
    if body.current_password.len() > MAX_PASSWORD_BYTES {
        return Err(invalid_credentials());
    }
    let (account_id, revision) = site
        .check_password(Some(owner.account_id), body.current_password)
        .await?;
    let password_hash = hash(body.new_password).await?;
    let mut tx = site.pool.begin().await.map_err(|_| unavailable())?;
    let revision: i64 = sqlx::query_scalar(
        "UPDATE memory_settings_owners SET password_hash=$3,password_revision=password_revision+1,password_set_at=clock_timestamp() WHERE account_id=$1 AND password_revision=$2 RETURNING password_revision",
    )
    .bind(account_id)
    .bind(revision)
    .bind(password_hash)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|_| unavailable())?
    .ok_or_else(|| Failure::changed().into_response())?;
    sqlx::query("DELETE FROM memory_settings_sessions WHERE account_id=$1")
        .bind(account_id)
        .execute(&mut *tx)
        .await
        .map_err(|_| unavailable())?;
    tx.commit().await.map_err(|_| unavailable())?;
    tracing::info!(account = %account_id, "settings password changed");
    site.start_session(account_id, revision, address).await
}
