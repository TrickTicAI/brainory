//! EX-39: the first-run guide. A new owner goes from a fresh install to
//! working memory in the browser, with no agent and no hand-edited file.
//!
//! `memory-service first-run` prepares an empty database (schema, the one
//! owner account, a setup code). The guide then walks through the password,
//! the database check, the address, an account, the models and the first
//! coding agent. Each step's state is worked out here from what the service
//! holds, so a guide that was closed half way opens again where it stopped.
//! Accounts and models are the site's ordinary pages and API; this module
//! adds only what they do not cover.
use super::{
    address::Address, issue_setup_code, refusal, unavailable, Settings, SettingsOwner, SetupCode,
};
use crate::memory::service::{error::Failure, host::stable, serving};
use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use memory_protocol::{
    memory::{ActorKind, Fence, Scope},
    Uuid,
};
use rand::RngCore;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::PgPool;

/// The one owner of an install that the guide sets up.
const OWNER: &str = "owner";
/// What an owner may do in their own install: the same set as operator
/// provisioning grants (`scripts/ops/memory-provision.py`).
const OWNER_CAPABILITIES: &[&str] = &[
    "recall",
    "remember",
    "correct",
    "forget",
    "mcp",
    "setup",
    "receipt",
    "memory.inspect",
    "memory.manage_content",
    "memory.manage_clients",
    "memory.manage_models",
    "memory.manage_recovery",
    "memory.manage_cases",
    "memory.manage_policy",
    "memory.export",
    "memory.erase",
    "memory.mark_useful",
    "memory.resolve_pointer",
    "memory.request_promotion",
    "memory.promotion_status",
    "memory.execute_promotion",
    "data.job",
    "data.preview",
];
const INSTALL_CODE_SECONDS: i64 = 30 * 60;
/// A coding agent's computer keeps working without anyone renewing anything;
/// the owner ends a host credential by revoking it.
const HOST_CREDENTIAL_DAYS: i64 = 3650;
/// An install step that was started but never reported back counts as
/// waiting for this long, then as not done.
const REPORT_WAIT_SECONDS: i64 = 10 * 60;
const CODE_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// What `memory-service first-run` did and what the owner needs next.
pub struct FirstRun {
    pub account_id: Uuid,
    /// False when the install already had its owner account.
    pub created: bool,
    /// The code for the first password; none when a password is already set.
    pub setup: Option<SetupCode>,
}

/// Prepares a new install: brings the schema up to date, creates the owner
/// account with its global memory when the database has no account, and issues
/// a setup code while no password is set. Safe to run again.
pub async fn first_run(pool: &PgPool, agent_url: &str) -> anyhow::Result<FirstRun> {
    crate::db::run_migrations(pool).await?;
    let mut tx = pool.begin().await?;
    // Two installers started together create one account, not two.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('tricktic-memory-first-run'))")
        .execute(&mut *tx)
        .await?;
    let accounts: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM memory_facade_accounts WHERE revoked_at IS NULL ORDER BY id LIMIT 2",
    )
    .fetch_all(&mut *tx)
    .await?;
    let ever: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_facade_accounts)")
        .fetch_one(&mut *tx)
        .await?;
    let (account_id, created) = match accounts.as_slice() {
        [account] => (*account, false),
        [] if !ever => (create_owner(&mut tx, agent_url).await?, true),
        [] => {
            anyhow::bail!("this install's account was closed; first-run sets up new installs only")
        }
        _ => anyhow::bail!("several memory accounts exist; first-run sets up new installs only"),
    };
    tx.commit().await?;
    let has_password: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM memory_settings_owners WHERE account_id=$1)",
    )
    .bind(account_id)
    .fetch_one(pool)
    .await?;
    let setup = if has_password {
        None
    } else {
        Some(issue_setup_code(pool, Some(account_id), false).await?)
    };
    Ok(FirstRun {
        account_id,
        created,
        setup,
    })
}

/// One account with global memory, open for use, and its owner grant. The
/// identifiers are derived as operator provisioning derives them, so projects
/// that agents open later (EX-18) join the same owner.
async fn create_owner(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    agent_url: &str,
) -> anyhow::Result<Uuid> {
    let user = stable(&["user", OWNER]);
    let authority = stable(&["authority", agent_url]);
    let account = stable(&["tenant", OWNER]);
    let binding = stable(&["binding", OWNER, "global_user", OWNER]);
    let grant = stable(&["owner-grant", binding.to_string().as_str()]);
    sqlx::query("INSERT INTO users(id,display_name) VALUES($1,'Owner')")
        .bind(user)
        .execute(&mut **tx)
        .await?;
    sqlx::query("INSERT INTO memory_facade_authorities(id,installation_id,base_url,epoch) VALUES($1,$2,$3,1)")
        .bind(authority)
        .bind(stable(&["installation", agent_url]))
        .bind(agent_url)
        .execute(&mut **tx)
        .await?;
    sqlx::query("INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES($1,$2,$3,$4)")
        .bind(account)
        .bind(user)
        .bind(authority)
        .bind(OWNER)
        .execute(&mut **tx)
        .await?;
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,NULL,'global_user',$3)")
        .bind(binding)
        .bind(account)
        .bind(OWNER)
        .execute(&mut **tx)
        .await?;
    // Open for use at once, as `enable-binding` leaves a binding (`serving`).
    sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode,paused) VALUES($1,false,ARRAY[1,1,1],1,false,'off',true)")
        .bind(binding)
        .execute(&mut **tx)
        .await?;
    let capabilities: Vec<String> = OWNER_CAPABILITIES.iter().map(|c| (*c).into()).collect();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$1,$4,ARRAY['normal','internal','sensitive'],false,clock_timestamp()+interval '100 years')")
        .bind(grant)
        .bind(binding)
        .bind(stable(&["owner-actor", OWNER]))
        .bind(&capabilities)
        .execute(&mut **tx)
        .await?;
    serving::enable(&mut **tx, binding, false).await?;
    Ok(account)
}

/// `GET /api/settings/v1/first-run/check`, before sign-in: whether the
/// install is far enough along to set a password at all, and whether its
/// guide is still ahead (no account has finished one). Never a refusal, and
/// nothing about the install beyond these three facts.
pub(super) async fn check(State(site): State<Settings>) -> Json<Value> {
    let database = match crate::db::schema_updates(&site.pool).await {
        Ok(Some((applied, total))) if applied < total => "needs_update",
        Ok(_) => "ready",
        Err(_) => "unavailable",
    };
    let (account, guide) = if database == "ready" {
        sqlx::query_as::<_, (bool, bool)>(
            "SELECT EXISTS(SELECT 1 FROM memory_facade_accounts WHERE revoked_at IS NULL),\
             NOT EXISTS(SELECT 1 FROM memory_first_run)",
        )
        .fetch_one(&site.pool)
        .await
        .unwrap_or((false, false))
    } else {
        (false, true)
    };
    Json(json!({"database": database, "account": account, "guide": guide}))
}

/// `GET /api/settings/v1/first-run`: every step this module knows, for the
/// signed-in owner.
pub(super) async fn state(
    State(site): State<Settings>,
    headers: HeaderMap,
) -> Result<Json<Value>, Response> {
    let owner = site.owner(&headers).await?;
    view(&site, &owner, &headers).await.map(Json)
}

pub(super) async fn view(
    site: &Settings,
    owner: &SettingsOwner,
    headers: &HeaderMap,
) -> Result<Value, Response> {
    let pool = &site.pool;
    let finished: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_first_run WHERE account_id=$1)")
            .bind(owner.account_id)
            .fetch_one(pool)
            .await
            .map_err(|_| unavailable())?;
    // `unchecked`: the database answers, but this sign-in may not read its
    // update history (the schema belongs to a separate migration role).
    let database = match crate::db::schema_updates(pool)
        .await
        .map_err(|_| unavailable())?
    {
        Some((applied, total)) => json!({
            "state": if applied == total { "ready" } else { "needs_update" },
            "applied": applied,
            "total": total,
        }),
        None => json!({"state": "unchecked", "applied": null, "total": null}),
    };
    let row = Address::row(pool).await.map_err(|_| unavailable())?;
    let row = super::address::seen(pool, row, headers)
        .await
        .map_err(|_| unavailable())?;
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .map(str::to_ascii_lowercase);
    Ok(json!({
        "finished": finished,
        "database": database,
        "address": site.address.view(row.as_ref(), host.as_deref()),
        "agent": agent(site, owner.account_id, row.as_ref().and_then(|row| row.agent_origin.clone())).await?,
    }))
}

/// `POST /api/settings/v1/first-run/database`: applies the schema updates this
/// build brings. Refused in plain words when the database sign-in may not
/// change the schema; then the owner's installer has to.
pub(super) async fn update_database(
    State(site): State<Settings>,
    headers: HeaderMap,
) -> Result<Json<Value>, Response> {
    let owner = site.owner(&headers).await?;
    crate::db::run_migrations(&site.pool)
        .await
        .map_err(|_| refusal(StatusCode::CONFLICT, "database_update_refused"))?;
    tracing::info!(account = %owner.account_id, "schema updated from the settings site");
    view(&site, &owner, &headers).await.map(Json)
}

/// `POST /api/settings/v1/first-run/finish`: the owner is done with the
/// guide. The site opens on its ordinary pages from now on; the guide stays
/// reachable from the menu.
pub(super) async fn finish(
    State(site): State<Settings>,
    headers: HeaderMap,
) -> Result<Json<Value>, Response> {
    let owner = site.owner(&headers).await?;
    sqlx::query("INSERT INTO memory_first_run(account_id) VALUES($1) ON CONFLICT DO NOTHING")
        .bind(owner.account_id)
        .execute(&site.pool)
        .await
        .map_err(|_| unavailable())?;
    view(&site, &owner, &headers).await.map(Json)
}

// ---- The first coding agent -------------------------------------------------

fn install_code_hash(code: &str) -> String {
    let normal: String = code
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    crate::auth::hash_settings_secret("install-code", &normal)
}

fn command(url: &str, code: &str) -> String {
    format!("curl -fsS {url}/api/memory/v1/host/install.py | python3 - --url {url} --code {code}")
}

/// The agent step: `connected` once an installer reported a working install
/// with the credential it was given (or the account already has a host
/// credential from before the guide), `failed` when the newest report says
/// the install did not work, `waiting` while a code is out.
async fn agent(site: &Settings, account: Uuid, remote: Option<String>) -> Result<Value, Response> {
    let pool = &site.pool;
    let healthy: Option<Value> = sqlx::query_scalar(
        "SELECT c.report FROM memory_host_install_codes c JOIN memory_host_credentials h ON h.id=c.host_credential_id \
         WHERE c.account_id=$1 AND c.reported_at IS NOT NULL AND c.report->>'overall_state'='healthy' \
         AND h.revoked_at IS NULL AND h.expires_at>clock_timestamp() ORDER BY c.reported_at DESC LIMIT 1",
    )
    .bind(account)
    .fetch_optional(pool)
    .await
    .map_err(|_| unavailable())?;
    let latest: Option<(bool, bool, bool, Option<Value>, i64)> = sqlx::query_as(
        "SELECT used_at IS NOT NULL,reported_at IS NOT NULL,\
         CASE WHEN used_at IS NULL THEN expires_at>clock_timestamp() \
         ELSE used_at>clock_timestamp()-make_interval(secs=>$2::double precision) END,\
         report,extract(epoch FROM expires_at)::bigint \
         FROM memory_host_install_codes WHERE account_id=$1 AND NOT requires_approval ORDER BY created_at DESC LIMIT 1",
    )
    .bind(account)
    .bind(REPORT_WAIT_SECONDS)
    .fetch_optional(pool)
    .await
    .map_err(|_| unavailable())?;
    let earlier: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM memory_host_credentials WHERE account_id=$1 AND revoked_at IS NULL AND expires_at>clock_timestamp())",
    )
    .bind(account)
    .fetch_one(pool)
    .await
    .map_err(|_| unavailable())?;
    let parts = |report: &Value, wanted: &str| -> Vec<String> {
        report["components"]
            .as_object()
            .map(|components| {
                components
                    .iter()
                    .filter(|(_, state)| state.as_str() == Some(wanted))
                    .map(|(name, _)| name.clone())
                    .collect()
            })
            .unwrap_or_default()
    };
    let (state, agents, failed, expires_at) = match (&healthy, &latest) {
        (Some(report), _) => ("connected", parts(report, "healthy"), Vec::new(), None),
        (None, Some((_, true, _, Some(report), _))) => (
            "failed",
            Vec::new(),
            [parts(report, "failed"), parts(report, "misconfigured")].concat(),
            None,
        ),
        (None, Some((used, false, true, _, expires_at))) => (
            "waiting",
            Vec::new(),
            Vec::new(),
            (!*used).then_some(*expires_at),
        ),
        (None, None) if earlier => ("connected", Vec::new(), Vec::new(), None),
        _ => ("todo", Vec::new(), Vec::new(), None),
    };
    Ok(json!({
        "state": state,
        "agents": agents,
        "failed": failed,
        "code_expires_at": expires_at,
        "remote": remote.is_some(),
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NewInstall {
    /// True: the agent runs on another computer and uses the HTTPS address.
    #[serde(default)]
    remote: bool,
}

/// `POST /api/settings/v1/first-run/agent`: a new one-time install step. The
/// code is shown once, inside the command; only its hash is kept, and an
/// earlier unused code stops working.
pub(super) async fn new_install(
    State(site): State<Settings>,
    headers: HeaderMap,
    Json(body): Json<NewInstall>,
) -> Result<Json<Value>, Response> {
    let owner = site.owner(&headers).await?;
    let pool = &site.pool;
    let remote = Address::row(pool)
        .await
        .map_err(|_| unavailable())?
        .and_then(|row| row.agent_origin);
    let url = agent_address(&site, body.remote, remote)
        .ok_or_else(|| refusal(StatusCode::CONFLICT, "no_agent_address"))?;
    let (code, expires_at) = issue_install_code(pool, owner.account_id, false).await?;
    let mut reply = view(&site, &owner, &headers).await?;
    reply["install"] =
        json!({"command": command(&url, &code), "expires_at": expires_at, "remote": body.remote});
    Ok(Json(reply))
}

/// The agent address an install step names; nothing when the agent is
/// remote and the install has no HTTPS agent address yet.
fn agent_address(site: &Settings, remote: bool, origin: Option<String>) -> Option<String> {
    match (remote, origin) {
        (true, origin) => origin,
        (false, _) => Some(site.config.agent_url.clone()),
    }
}

/// A new one-time install code. Only its hash is kept, and an earlier unused
/// code of the same kind stops working. A code from Connected agents
/// (`approval`) gives a credential that waits for the owner's approval.
async fn issue_install_code(
    pool: &PgPool,
    account: Uuid,
    approval: bool,
) -> Result<(String, i64), Response> {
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
    let mut tx = pool.begin().await.map_err(|_| unavailable())?;
    sqlx::query("UPDATE memory_host_install_codes SET expires_at=clock_timestamp() WHERE account_id=$1 AND requires_approval=$2 AND used_at IS NULL AND expires_at>clock_timestamp()")
        .bind(account)
        .bind(approval)
        .execute(&mut *tx)
        .await
        .map_err(|_| unavailable())?;
    let expires_at: i64 = sqlx::query_scalar(
        "INSERT INTO memory_host_install_codes(id,account_id,code_hash,expires_at,requires_approval) \
         VALUES($1,$2,$3,clock_timestamp()+make_interval(secs=>$4::double precision),$5) \
         RETURNING extract(epoch FROM expires_at)::bigint",
    )
    .bind(Uuid::new_v4())
    .bind(account)
    .bind(install_code_hash(&code))
    .bind(INSTALL_CODE_SECONDS)
    .bind(approval)
    .fetch_one(&mut *tx)
    .await
    .map_err(|_| unavailable())?;
    tx.commit().await.map_err(|_| unavailable())?;
    Ok((code, expires_at))
}

/// EX-65: `POST /api/memory/v1/hosts/connect` from Connected agents. The same
/// one copyable line as the guide's agent step, for one more computer. The
/// line carries a one-time code, never a credential, and the credential the
/// computer gets for it does nothing until the owner approves that computer
/// on the same page.
pub(super) async fn connect_line(
    site: &Settings,
    signed: &super::Signed,
    scope: &Scope,
    fence: &Fence,
    body: &Value,
) -> Result<Response, Response> {
    let manage = scope.actor_kind == ActorKind::Owner
        && !scope.read_only
        && scope
            .capabilities
            .iter()
            .any(|c| c == "memory.manage_clients");
    if !manage || scope.tenant_id != signed.account_id {
        return Err(Failure::denied().into_response());
    }
    let remote = match body {
        Value::Null => false,
        Value::Object(o) if o.keys().all(|k| k == "remote") => match o.get("remote") {
            None => false,
            Some(Value::Bool(remote)) => *remote,
            Some(_) => return Err(Failure::invalid().into_response()),
        },
        _ => return Err(Failure::invalid().into_response()),
    };
    // The owner's view must still be current, as for every page mutation.
    site.authority
        .recheck(scope, fence)
        .await
        .map_err(IntoResponse::into_response)?;
    let origin = Address::row(&site.pool)
        .await
        .map_err(|_| unavailable())?
        .and_then(|row| row.agent_origin);
    let url = agent_address(site, remote, origin)
        .ok_or_else(|| refusal(StatusCode::CONFLICT, "no_agent_address"))?;
    let (code, expires_at) = issue_install_code(&site.pool, signed.account_id, true).await?;
    Ok(Json(json!({
        "contract_version": "tricktic.memory.controls.v1",
        "command": command(&url, &code),
        "expires_at": expires_at,
        "remote": remote,
        "approval_required": true,
    }))
    .into_response())
}

/// `POST /api/memory/v1/host/install-code` on the agent listener: the
/// installer on a coding agent's computer exchanges the one-time code for that
/// computer's host credential. Every refusal looks the same.
pub(in crate::memory::service) async fn redeem_install_code(
    pool: &PgPool,
    code: &str,
) -> Result<Value, Failure> {
    let refused = || Failure::new(StatusCode::FORBIDDEN, "install_code_refused");
    if code.len() > 128 {
        return Err(refused());
    }
    let unavailable = |_| Failure::unavailable();
    let mut tx = pool.begin().await.map_err(unavailable)?;
    let row: Option<(Uuid, Uuid, bool)> = sqlx::query_as(
        "UPDATE memory_host_install_codes c SET used_at=clock_timestamp() FROM memory_facade_accounts a \
         WHERE c.code_hash=$1 AND c.used_at IS NULL AND c.expires_at>clock_timestamp() \
         AND a.id=c.account_id AND a.revoked_at IS NULL RETURNING c.id,c.account_id,c.requires_approval",
    )
    .bind(install_code_hash(code))
    .fetch_optional(&mut *tx)
    .await
    .map_err(unavailable)?;
    let (id, account, approval) = row.ok_or_else(refused)?;
    let mut secret = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut secret);
    let token = format!("memhost_{}", hex::encode(secret));
    let credential = Uuid::new_v4();
    let expires_at: i64 = sqlx::query_scalar(
        "INSERT INTO memory_host_credentials(id,account_id,token_hash,expires_at,approved_at) \
         VALUES($1,$2,$3,clock_timestamp()+make_interval(days=>$4::int),CASE WHEN $5 THEN NULL ELSE clock_timestamp() END) \
         RETURNING extract(epoch FROM expires_at)::bigint",
    )
    .bind(credential)
    .bind(account)
    .bind(crate::auth::hash_secret(&token))
    .bind(HOST_CREDENTIAL_DAYS as i32)
    .bind(approval)
    .fetch_one(&mut *tx)
    .await
    .map_err(unavailable)?;
    sqlx::query("UPDATE memory_host_install_codes SET host_credential_id=$2 WHERE id=$1")
        .bind(id)
        .bind(credential)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)?;
    tracing::info!(account = %account, credential = %credential, approval, "host credential issued for an install code");
    Ok(json!({
        "tenant": account,
        "credential_id": credential,
        "token": token,
        "expires_at": expires_at,
        "approval": if approval { "pending" } else { "approved" },
    }))
}

/// `POST /api/memory/v1/host/install-report` on the agent listener: the
/// installer says how its install went, signed with the credential it was
/// just given. That the report arrives proves the credential reached the
/// computer and works; what it says tells the guide which agents were set up.
pub(in crate::memory::service) async fn record_install_report(
    pool: &PgPool,
    token: &str,
    report: &Value,
) -> Result<bool, Failure> {
    let state = report["overall_state"]
        .as_str()
        .filter(|state| matches!(*state, "healthy" | "misconfigured" | "unsupported"))
        .ok_or_else(Failure::invalid)?;
    // Only names and states this service knows are kept; nothing else an
    // installer sends reaches the owner's page.
    let components: serde_json::Map<String, Value> = report["components"]
        .as_object()
        .ok_or_else(Failure::invalid)?
        .iter()
        .filter_map(|(name, value)| {
            let state = value.as_str()?;
            (matches!(
                name.as_str(),
                "claude" | "codex" | "muse" | "agy" | "instructions" | "agents"
            ) && matches!(
                state,
                "healthy" | "misconfigured" | "unsupported" | "failed"
            ))
            .then(|| (name.clone(), json!(state)))
        })
        .collect();
    // EX-65: the computer's name and client version for Connected agents,
    // from installers that send them; an unusable value is dropped.
    let hostname = report["hostname"]
        .as_str()
        .and_then(crate::memory::service::controls::clean_hostname);
    let version = report["client_version"].as_str().filter(|v| {
        !v.is_empty()
            && v.len() <= 64
            && v.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.+".contains(&b))
    });
    // EX-79: whether each agent's own built-in memory is off. Each report
    // replaces the whole snapshot, so an installer that does not send it
    // leaves no stale answer on the page.
    let builtin = crate::memory::service::controls::builtin_memory(&report["builtin_memory"]);
    let mut agents = components.clone();
    let mut summary = json!({"overall_state": state, "components": components});
    if let Some(builtin) = builtin {
        agents.insert("builtin_memory".into(), builtin.clone());
        summary["builtin_memory"] = builtin;
    }
    let unavailable = |_| Failure::unavailable();
    let mut tx = pool.begin().await.map_err(unavailable)?;
    let credential: Option<(Uuid, bool)> = sqlx::query_as(
        "UPDATE memory_host_credentials SET reported_at=clock_timestamp(),report_state=$2,agents=$3,\
         hostname=coalesce($4,hostname),client_version=coalesce($5,client_version) \
         WHERE token_hash=$1 AND revoked_at IS NULL AND expires_at>clock_timestamp() \
         RETURNING id,approved_at IS NOT NULL",
    )
    .bind(crate::auth::hash_secret(token))
    .bind(state)
    .bind(Value::Object(agents))
    .bind(hostname)
    .bind(version)
    .fetch_optional(&mut *tx)
    .await
    .map_err(unavailable)?;
    let (id, approved) = credential.ok_or_else(Failure::denied)?;
    sqlx::query(
        "UPDATE memory_host_install_codes SET reported_at=clock_timestamp(),report=$2 WHERE host_credential_id=$1",
    )
    .bind(id)
    .bind(summary)
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(approved)
}
