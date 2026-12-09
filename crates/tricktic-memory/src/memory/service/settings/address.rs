//! EX-39: how the owner reaches this install from other devices.
//!
//! As installed, the site and the agent API answer on this computer only. In
//! the first-run guide the owner may add an HTTPS address they already have in
//! front of Memory (Tailscale, their own proxy), or install a certificate and
//! have Memory serve HTTPS itself (`tls`). The choice is one row; it is
//! applied when the service starts and again whenever the owner changes it,
//! without a restart. Plain HTTP stays on this computer.
use super::{refusal, tls, unavailable, Origin, Settings, SettingsConfig};
use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::Response,
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::PgPool;
use std::{
    path::PathBuf,
    sync::{Mutex, RwLock},
};
use time::OffsetDateTime;

pub(super) const DEFAULT_SITE_PORT: u16 = 8443;
pub(super) const DEFAULT_AGENT_PORT: u16 = 8444;
/// The guide warns this long before an installed certificate runs out.
const WARN_DAYS: i64 = 21;

#[derive(Clone, Debug, sqlx::FromRow)]
pub(super) struct Row {
    mode: String,
    site_origin: Option<String>,
    pub(super) agent_origin: Option<String>,
    site_port: Option<i32>,
    agent_port: Option<i32>,
    verified: bool,
}

pub(super) struct Address {
    /// Addresses the owner added in the site, beside the configured ones.
    origins: RwLock<Vec<Origin>>,
    listeners: tls::Listeners,
    directory: Option<PathBuf>,
    /// The installed certificate's end date, and why it is not served if not.
    certificate: Mutex<(Option<OffsetDateTime>, Option<tls::Problem>)>,
}

impl Address {
    pub(super) fn new(config: &SettingsConfig) -> Self {
        Self {
            origins: RwLock::default(),
            listeners: tls::Listeners::new(config.tls_bind),
            directory: config.tls_directory.clone().or_else(tls::directory),
            certificate: Mutex::default(),
        }
    }

    /// The owner-added address a request's `Host` names, if any.
    pub(super) fn admits(&self, host: &str) -> Option<Origin> {
        self.origins
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|origin| origin.authority == host)
            .cloned()
    }

    fn admit(&self, origins: Vec<Origin>) {
        *self.origins.write().unwrap_or_else(|e| e.into_inner()) = origins;
    }

    fn note(&self, expires_at: Option<OffsetDateTime>, problem: Option<tls::Problem>) {
        *self.certificate.lock().unwrap_or_else(|e| e.into_inner()) = (expires_at, problem);
    }

    pub(super) async fn row(pool: &PgPool) -> Result<Option<Row>, sqlx::Error> {
        sqlx::query_as(
            "SELECT mode,site_origin,agent_origin,site_port,agent_port,verified_at IS NOT NULL AS verified \
             FROM memory_site_address",
        )
        .fetch_optional(pool)
        .await
    }

    /// At start: applies the saved choice. A certificate that cannot be served
    /// (run out, port taken) is reported in the guide and never stops the
    /// service; the site still answers on this computer.
    pub(super) async fn open(&self, pool: &PgPool, site: Router, agents: Router) {
        self.listeners.attach(site, agents);
        let Ok(Some(row)) = Self::row(pool).await else {
            return;
        };
        let Some(origin) = row
            .site_origin
            .as_deref()
            .and_then(|o| Origin::parse(o).ok())
        else {
            return;
        };
        self.admit(vec![origin]);
        if row.mode != "certificate" {
            return;
        }
        let served = async {
            let (certificate, key) = self
                .directory
                .as_deref()
                .and_then(tls::load)
                .ok_or(tls::Problem::Storage)?;
            let installed = tls::Installed::parse(&certificate, &key)?;
            let port = |value: Option<i32>| {
                value
                    .and_then(|port| u16::try_from(port).ok())
                    .ok_or(tls::Problem::Port)
            };
            self.listeners
                .serve(&installed, port(row.site_port)?, port(row.agent_port)?)
                .await?;
            Ok::<_, tls::Problem>(installed.expires_at)
        };
        match served.await {
            Ok(expires_at) => self.note(Some(expires_at), None),
            Err(problem) => {
                tracing::warn!(
                    reason = problem.code(),
                    "installed certificate is not served"
                );
                self.note(None, Some(problem));
            }
        }
    }

    /// The address step as the guide shows it. `host` is the request's own
    /// `Host`, so the page knows whether it is already open at the new address.
    pub(super) fn view(&self, row: Option<&Row>, host: Option<&str>) -> Value {
        let (expires_at, problem) = *self.certificate.lock().unwrap_or_else(|e| e.into_inner());
        let mode = row.map(|row| row.mode.as_str());
        let here = row
            .and_then(|row| row.site_origin.as_deref())
            .and_then(|origin| Origin::parse(origin).ok())
            .is_some_and(|origin| host == Some(origin.authority.as_str()));
        let certificate = (mode == Some("certificate")).then(|| {
            let days_left = expires_at.map(|at| (at - OffsetDateTime::now_utc()).whole_days());
            json!({
                "expires_at": expires_at.map(OffsetDateTime::unix_timestamp),
                "days_left": days_left,
                "expires_soon": days_left.is_some_and(|days| days <= WARN_DAYS),
            })
        });
        let state = match row {
            None => "todo",
            Some(_) if problem.is_some() => "failed",
            Some(row) if row.mode == "local" || row.verified => "done",
            Some(_) => "waiting",
        };
        json!({
            "state": state,
            "mode": mode,
            "site_origin": row.and_then(|row| row.site_origin.as_deref()),
            "agent_origin": row.and_then(|row| row.agent_origin.as_deref()),
            "site_port": row.and_then(|row| row.site_port),
            "agent_port": row.and_then(|row| row.agent_port),
            "certificate": certificate,
            "problem": problem.map(tls::Problem::code),
            "here": here,
            "default_site_port": DEFAULT_SITE_PORT,
            "default_agent_port": DEFAULT_AGENT_PORT,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, tag = "mode", rename_all = "snake_case")]
pub(super) enum Change {
    /// This computer only, as installed.
    Local,
    /// An HTTPS address the owner already has in front of Memory.
    Address {
        site_origin: String,
        #[serde(default)]
        agent_origin: Option<String>,
    },
    /// Memory serves HTTPS itself with the owner's certificate.
    Certificate {
        /// The name in the certificate that the owner's devices will use.
        host: String,
        #[serde(default)]
        site_port: Option<u16>,
        #[serde(default)]
        agent_port: Option<u16>,
        certificate: String,
        private_key: String,
    },
}

fn bad(code: &'static str) -> Response {
    refusal(StatusCode::BAD_REQUEST, code)
}

/// An address off this computer: `https://` and nothing after the name.
fn https(value: &str) -> Option<Origin> {
    Origin::parse(value.trim())
        .ok()
        .filter(|origin| origin.secure)
}

/// A host name or IP address as it appears in an address: no scheme, port or path.
fn host_name(value: &str) -> Option<String> {
    let host = value.trim().to_ascii_lowercase();
    let plain = !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
    plain.then_some(host)
}

fn https_origin(host: &str, port: u16) -> String {
    if port == 443 {
        format!("https://{host}")
    } else {
        format!("https://{host}:{port}")
    }
}

/// `PUT /api/settings/v1/first-run/address`: the owner's choice, checked,
/// applied at once and saved. Answers with the guide's new state.
pub(super) async fn change(
    State(site): State<Settings>,
    headers: HeaderMap,
    Json(change): Json<Change>,
) -> Result<Json<Value>, Response> {
    let owner = site.owner(&headers).await?;
    let address = &site.address;
    let saved: (
        &str,
        Option<String>,
        Option<String>,
        Option<u16>,
        Option<u16>,
    ) = match change {
        Change::Local => {
            address.listeners.stop().await;
            address.admit(Vec::new());
            address.note(None, None);
            if let Some(directory) = &address.directory {
                tls::remove(directory);
            }
            ("local", None, None, None, None)
        }
        Change::Address {
            site_origin,
            agent_origin,
        } => {
            let not_https = || bad("address_not_https");
            let origin = https(&site_origin).ok_or_else(not_https)?;
            let agents = match agent_origin
                .as_deref()
                .filter(|value| !value.trim().is_empty())
            {
                Some(value) => Some(https(value).ok_or_else(not_https)?),
                None => None,
            };
            address.listeners.stop().await;
            address.note(None, None);
            // A certificate installed earlier is no longer used: do not keep its key.
            if let Some(directory) = &address.directory {
                tls::remove(directory);
            }
            let text = origin.text.clone();
            address.admit(vec![origin]);
            ("address", Some(text), agents.map(|o| o.text), None, None)
        }
        Change::Certificate {
            host,
            site_port,
            agent_port,
            certificate,
            private_key,
        } => {
            let host = host_name(&host).ok_or_else(|| bad("address_not_a_name"))?;
            let site_port = site_port.unwrap_or(DEFAULT_SITE_PORT);
            let agent_port = agent_port.unwrap_or(DEFAULT_AGENT_PORT);
            if site_port == 0 || agent_port == 0 || site_port == agent_port {
                return Err(bad("ports_not_usable"));
            }
            let problem = |problem: tls::Problem| match problem {
                tls::Problem::Port | tls::Problem::Storage => {
                    refusal(StatusCode::CONFLICT, problem.code())
                }
                _ => bad(problem.code()),
            };
            let installed = tls::Installed::parse(&certificate, &private_key).map_err(problem)?;
            if !installed.names(&host) {
                return Err(problem(tls::Problem::Name));
            }
            let origin = Origin::parse(&https_origin(&host, site_port))
                .map_err(|_| bad("address_not_a_name"))?;
            let directory = address
                .directory
                .as_deref()
                .ok_or_else(|| problem(tls::Problem::Storage))?;
            // Ports first: a port that cannot be opened must leave the saved
            // certificate, the listeners and the row as they were.
            address
                .listeners
                .serve(&installed, site_port, agent_port)
                .await
                .map_err(problem)?;
            tls::save(directory, &certificate, &private_key).map_err(problem)?;
            address.note(Some(installed.expires_at), None);
            let text = origin.text.clone();
            address.admit(vec![origin]);
            (
                "certificate",
                Some(text),
                Some(https_origin(&host, agent_port)),
                Some(site_port),
                Some(agent_port),
            )
        }
    };
    let (mode, site_origin, agent_origin, site_port, agent_port) = saved;
    // The check that the address works is kept only while the address is the same.
    sqlx::query(
        "INSERT INTO memory_site_address(mode,site_origin,agent_origin,site_port,agent_port) VALUES($1,$2,$3,$4,$5) \
         ON CONFLICT(only_row) DO UPDATE SET mode=excluded.mode,site_origin=excluded.site_origin,\
         agent_origin=excluded.agent_origin,site_port=excluded.site_port,agent_port=excluded.agent_port,\
         verified_at=CASE WHEN memory_site_address.site_origin IS NOT DISTINCT FROM excluded.site_origin \
         THEN memory_site_address.verified_at END,updated_at=clock_timestamp()",
    )
    .bind(mode)
    .bind(site_origin)
    .bind(agent_origin)
    .bind(site_port.map(i32::from))
    .bind(agent_port.map(i32::from))
    .execute(&site.pool)
    .await
    .map_err(|_| unavailable())?;
    tracing::info!(account = %owner.account_id, mode, "settings address changed");
    super::first_run::view(&site, &owner, &headers)
        .await
        .map(Json)
}

/// Marks the address as working once the signed-in owner uses the site
/// through it. Returns the row as it is afterwards.
pub(super) async fn seen(
    pool: &PgPool,
    row: Option<Row>,
    headers: &HeaderMap,
) -> Result<Option<Row>, sqlx::Error> {
    let Some(mut row) = row else { return Ok(None) };
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::to_ascii_lowercase);
    let through = row
        .site_origin
        .as_deref()
        .and_then(|origin| Origin::parse(origin).ok())
        .is_some_and(|origin| host.as_deref() == Some(origin.authority.as_str()));
    if through && !row.verified {
        sqlx::query("UPDATE memory_site_address SET verified_at=clock_timestamp() WHERE verified_at IS NULL")
            .execute(pool)
            .await?;
        row.verified = true;
    }
    Ok(Some(row))
}

/// `memory-service first-run --address`: the HTTPS address the owner already
/// has in front of a server without a screen, saved before anyone can open the
/// site. The same rule as in the guide: `https://` and nothing after the name.
/// A running service uses it from its next start. Returns the address as saved.
pub async fn preset(
    pool: &PgPool,
    site_origin: &str,
    agent_origin: Option<&str>,
) -> anyhow::Result<String> {
    let secure = |value: &str| {
        https(value).map(|origin| origin.text).ok_or_else(|| {
            anyhow::anyhow!(
                "an address must be https:// followed by the name, with nothing after it"
            )
        })
    };
    let site = secure(site_origin)?;
    let agents = agent_origin.map(secure).transpose()?;
    let certificate: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM memory_site_address WHERE mode='certificate')",
    )
    .fetch_one(pool)
    .await?;
    if certificate {
        anyhow::bail!("this install serves its own certificate; change the address in the site");
    }
    sqlx::query(
        "INSERT INTO memory_site_address(mode,site_origin,agent_origin) VALUES('address',$1,$2) \
         ON CONFLICT(only_row) DO UPDATE SET mode='address',site_origin=excluded.site_origin,\
         agent_origin=excluded.agent_origin,site_port=NULL,agent_port=NULL,\
         verified_at=CASE WHEN memory_site_address.site_origin IS NOT DISTINCT FROM excluded.site_origin \
         THEN memory_site_address.verified_at END,updated_at=clock_timestamp()",
    )
    .bind(&site)
    .bind(agents)
    .execute(pool)
    .await?;
    Ok(site)
}
