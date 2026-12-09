//! EX-65: controls v1 in the service (ADR 0007, `docs/specs/memory-controls-v1.md`).
//!
//! Capture policy at account, project and session level, and the computers
//! connected to this account with what they cover. Policy is stored as the
//! owner asked and applied to each project's own store state (mode, pause and
//! a new policy epoch), so every existing admission gate enforces it; nothing
//! here trusts what a client says about itself.
use super::*;
use crate::memory::store::items::Access;
use memory_protocol::memory::{Coverage, CoverageState};
use sqlx::{Postgres, Transaction};
use time::OffsetDateTime;

pub(super) const CONTRACT: &str = "tricktic.memory.controls.v1";
const CAPABILITIES: &str = "/api/memory/v1/controls/capabilities";
const POLICY: &str = "/api/memory/v1/controls/policy";
const HOSTS: &str = "/api/memory/v1/hosts";
pub(super) const CONNECT: &str = "/api/memory/v1/hosts/connect";
/// A computer not heard from for this long makes coverage incomplete.
pub(super) const FRESH_DAYS: i64 = 7;
const LONGEST_PAUSE_DAYS: i64 = 366;
const MAX_EXCLUSIONS: usize = 200;
const HOST_PAGE: i64 = 50;
const LOCATIONS: [&str; 2] = ["local", "cloud"];

/// The policy-epoch slot each level moves (the document exclusion trigger
/// already uses the first two the same way).
const ACCOUNT_EPOCH: usize = 0;
const PROJECT_EPOCH: usize = 1;
const SESSION_EPOCH: usize = 2;

pub(super) fn handles(r: &Dispatch) -> bool {
    let path = r.path.as_str();
    path == CAPABILITIES
        || path == POLICY
        || path == HOSTS
        || path == CONNECT
        || (path.starts_with("/api/memory/v1/hosts/")
            && (path.ends_with("/approve") || path.ends_with("/disconnect")))
}

pub(super) async fn dispatch(a: &Authority, r: Dispatch) -> Result<DispatchReply, Failure> {
    let (status, body) = match (r.method.as_str(), r.path.as_str()) {
        // Through the ADE adapter; the listeners answer it before dispatch.
        ("GET", CAPABILITIES) => (
            200,
            a.controls_capabilities(r.scope.clone(), r.fence.clone())
                .await?,
        ),
        ("GET", POLICY) => (200, get_policy(a, &r).await?),
        ("PUT", POLICY) => put_policy(a, &r).await?,
        ("GET", HOSTS) => (200, list_hosts(a, &r).await?),
        // The connect line names this service's agent address, which only
        // the settings site knows; it answers this route itself.
        ("POST", CONNECT) => return Err(Failure::unsupported()),
        ("POST", path) if path.ends_with("/approve") => (200, host_action(a, &r, true).await?),
        ("POST", path) if path.ends_with("/disconnect") => (200, host_action(a, &r, false).await?),
        _ => return Err(Failure::invalid()),
    };
    Ok(DispatchReply {
        contract_version: ADAPTER_VERSION.into(),
        request_id: r.request_id,
        scope: r.scope,
        fence: r.fence,
        status,
        body,
        retry_after_seconds: None,
        receipt_id: None,
        download: None,
    })
}

// ---- Modes and pauses --------------------------------------------------------

fn rank(mode: &str) -> Option<u8> {
    match mode {
        "off" => Some(0),
        "read_only" => Some(1),
        "learn" => Some(2),
        _ => None,
    }
}
fn mode_name(rank: u8) -> &'static str {
    ["off", "read_only", "learn"][usize::from(rank.min(2))]
}

/// One level as saved. A level that was never saved has no row.
#[derive(sqlx::FromRow, Clone, Debug)]
struct Saved {
    revision: i64,
    mode: String,
    paused: bool,
    paused_until: Option<OffsetDateTime>,
    allowed_processing_locations: Option<Vec<String>>,
    promote_sensitive: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Pause {
    on: bool,
    until: Option<OffsetDateTime>,
}
impl Pause {
    const NONE: Self = Self {
        on: false,
        until: None,
    };
    fn of(saved: &Saved, now: OffsetDateTime) -> Self {
        let on = saved.paused && saved.paused_until.is_none_or(|end| end > now);
        Self {
            on,
            until: if on { saved.paused_until } else { None },
        }
    }
    /// Pause is OR; it lasts until the last active pause ends.
    fn or(self, other: Self) -> Self {
        match (self.on, other.on) {
            (true, true) => Self {
                on: true,
                until: self.until.zip(other.until).map(|(a, b)| a.max(b)),
            },
            (true, false) => self,
            _ => other,
        }
    }
    fn json(self) -> Value {
        json!({"paused": self.on, "paused_until": self.until.map(crate::memory::store::items::formatted)})
    }
}

/// What the levels above a project or session make of it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Target {
    mode: u8,
    pause: Pause,
}

const SAVED: &str = "SELECT revision,mode,paused,paused_until,allowed_processing_locations,promote_sensitive FROM memory_control_policies";

async fn load(
    tx: &mut Transaction<'static, Postgres>,
    account: Uuid,
    level: &str,
    binding: Option<Uuid>,
    session: Option<&str>,
) -> Result<Option<Saved>, Failure> {
    sqlx::query_as(&format!("{SAVED} WHERE account_id=$1 AND level=$2 AND binding_id IS NOT DISTINCT FROM $3 AND session_id IS NOT DISTINCT FROM $4"))
        .bind(account).bind(level).bind(binding).bind(session)
        .fetch_optional(&mut **tx).await.map_err(|_| Failure::unavailable())
}

/// The account level with its defaults: no restriction, every location.
fn account_target(account: Option<&Saved>, now: OffsetDateTime) -> Target {
    Target {
        mode: account.and_then(|s| rank(&s.mode)).unwrap_or(2),
        pause: account.map_or(Pause::NONE, |s| Pause::of(s, now)),
    }
}

/// A project's own wish. Without a row of its own it inherits once the
/// account has a policy, and otherwise keeps the mode it was provisioned with.
fn project_desire(
    account: Option<&Saved>,
    project: Option<&Saved>,
    state: (u8, bool),
) -> (String, Pause, Option<OffsetDateTime>) {
    match (project, account) {
        (Some(p), _) => (
            p.mode.clone(),
            Pause {
                on: p.paused,
                until: p.paused_until,
            },
            p.paused_until,
        ),
        (None, Some(_)) => ("inherit".into(), Pause::NONE, None),
        (None, None) => (
            mode_name(state.0).into(),
            Pause {
                on: state.1,
                until: None,
            },
            None,
        ),
    }
}

fn project_target(
    account: Option<&Saved>,
    project: Option<&Saved>,
    state: (u8, bool),
    now: OffsetDateTime,
) -> Target {
    let parent = account_target(account, now);
    let (mode, pause, _) = project_desire(account, project, state);
    let own = rank(&mode).unwrap_or(parent.mode);
    let pause = match project {
        Some(p) => Pause::of(p, now),
        None => pause,
    };
    Target {
        mode: own.min(parent.mode),
        pause: parent.pause.or(pause),
    }
}

/// A session's own row narrows its project's current target.
fn session_target(project: Target, session: Option<&Saved>, now: OffsetDateTime) -> Target {
    match session {
        None => project,
        Some(s) => Target {
            mode: rank(&s.mode).unwrap_or(project.mode).min(project.mode),
            pause: project.pause.or(Pause::of(s, now)),
        },
    }
}

#[derive(sqlx::FromRow)]
struct State {
    binding_id: Uuid,
    mode: String,
    paused: bool,
    policy_epochs: Vec<i64>,
    restore_ready: bool,
}

/// The live, ready bindings a policy applies to: the account's projects and
/// its own memory (business contexts keep their own controls).
const BINDINGS: &str = "SELECT s.binding_id,s.mode,s.paused,s.policy_epochs,s.restore_ready FROM memory_item_store_state s JOIN memory_facade_bindings b ON b.id=s.binding_id WHERE b.account_id=$1 AND b.revoked_at IS NULL AND b.scope_type<>'business_context' AND s.fixture_only=$2";

async fn states(
    tx: &mut Transaction<'static, Postgres>,
    account: Uuid,
    fixture: bool,
    only: Option<Uuid>,
    lock: bool,
) -> Result<Vec<State>, Failure> {
    sqlx::query_as(&format!(
        "{BINDINGS} AND ($3::uuid IS NULL OR s.binding_id=$3) ORDER BY s.binding_id{}",
        if lock { " FOR UPDATE OF s" } else { "" }
    ))
    .bind(account)
    .bind(fixture)
    .bind(only)
    .fetch_all(&mut **tx)
    .await
    .map_err(|_| Failure::unavailable())
}

/// Write one binding's target into its store state with a new epoch in
/// `slot`. A binding that is not open for service keeps its closed state.
async fn apply(
    tx: &mut Transaction<'static, Postgres>,
    state: &State,
    target: Target,
    slot: usize,
) -> Result<(), Failure> {
    let current = (rank(&state.mode).unwrap_or(1), state.paused);
    if !state.restore_ready || current == (target.mode, target.pause.on) {
        return Ok(());
    }
    let mut epochs = state.policy_epochs.clone();
    let index = slot.min(epochs.len().saturating_sub(1));
    epochs[index] = epochs[index].checked_add(1).ok_or_else(Failure::invalid)?;
    // Existing triggers revoke capture admissions, cancel model jobs and fence
    // retrieval at the new epoch.
    sqlx::query(
        "UPDATE memory_item_store_state SET mode=$2,paused=$3,policy_epochs=$4 WHERE binding_id=$1",
    )
    .bind(state.binding_id)
    .bind(mode_name(target.mode))
    .bind(target.pause.on)
    .bind(&epochs)
    .execute(&mut **tx)
    .await
    .map_err(|_| Failure::unavailable())?;
    Ok(())
}

/// Recompute and apply every ready binding of an account.
async fn apply_account(
    tx: &mut Transaction<'static, Postgres>,
    account: Uuid,
    fixture: bool,
    only: Option<Uuid>,
    slot: usize,
) -> Result<(), Failure> {
    let now = OffsetDateTime::now_utc();
    let saved = load(tx, account, "account", None, None).await?;
    for state in states(tx, account, fixture, only, true).await? {
        let project = load(tx, account, "project", Some(state.binding_id), None).await?;
        let target = project_target(
            saved.as_ref(),
            project.as_ref(),
            (rank(&state.mode).unwrap_or(1), state.paused),
            now,
        );
        apply(tx, &state, target, slot).await?;
    }
    Ok(())
}

/// The worker's half of a pause with an end: once it ends the level is
/// unpaused (a new revision) and its projects are applied again.
pub(in crate::memory) async fn release_due(
    context: &crate::memory::runtime_authority::RuntimeAuthority,
) -> crate::memory::store::items::Result<usize> {
    use crate::memory::store::items::Error;
    if !context.enabled() {
        return Err(Error::Unavailable);
    }
    let mut tx = context.pool().begin().await?;
    let due: Vec<(Uuid, String, Option<Uuid>)> = sqlx::query_as("UPDATE memory_control_policies SET paused=false,paused_until=NULL,revision=revision+1,updated_at=clock_timestamp(),updated_by=NULL WHERE id IN (SELECT id FROM memory_control_policies WHERE paused AND paused_until<=clock_timestamp() ORDER BY paused_until LIMIT 64 FOR UPDATE SKIP LOCKED) RETURNING account_id,level,binding_id")
        .fetch_all(&mut *tx).await?;
    for (account, level, binding) in &due {
        let only = (level != "account").then_some(*binding).flatten();
        let slot = match level.as_str() {
            "account" => ACCOUNT_EPOCH,
            "project" => PROJECT_EPOCH,
            _ => SESSION_EPOCH,
        };
        if level == "session" {
            bump(&mut tx, *account, context.fixture(), only, slot)
                .await
                .map_err(|_| Error::Unavailable)?;
        } else {
            apply_account(&mut tx, *account, context.fixture(), only, slot)
                .await
                .map_err(|_| Error::Unavailable)?;
        }
    }
    tx.commit().await?;
    Ok(due.len())
}

/// A session row changed: its project's pages and agents see a new epoch.
async fn bump(
    tx: &mut Transaction<'static, Postgres>,
    account: Uuid,
    fixture: bool,
    binding: Option<Uuid>,
    slot: usize,
) -> Result<(), Failure> {
    for state in states(tx, account, fixture, binding, true).await? {
        if !state.restore_ready {
            continue;
        }
        let mut epochs = state.policy_epochs.clone();
        let index = slot.min(epochs.len().saturating_sub(1));
        epochs[index] = epochs[index].checked_add(1).ok_or_else(Failure::invalid)?;
        sqlx::query("UPDATE memory_item_store_state SET policy_epochs=$2 WHERE binding_id=$1")
            .bind(state.binding_id)
            .bind(&epochs)
            .execute(&mut **tx)
            .await
            .map_err(|_| Failure::unavailable())?;
    }
    Ok(())
}

/// EX-18: a project created on first use follows its account's policy.
pub(super) async fn adopt(pool: &PgPool, binding: Uuid) -> Result<(), Failure> {
    let mut tx = pool.begin().await.map_err(|_| Failure::unavailable())?;
    let account: Option<(Uuid, bool)> = sqlx::query_as("SELECT b.account_id,s.fixture_only FROM memory_facade_bindings b JOIN memory_item_store_state s ON s.binding_id=b.id WHERE b.id=$1")
        .bind(binding).fetch_optional(&mut *tx).await.map_err(|_| Failure::unavailable())?;
    let Some((account, fixture)) = account else {
        return Ok(());
    };
    if load(&mut tx, account, "account", None, None)
        .await?
        .is_some()
    {
        apply_account(&mut tx, account, fixture, Some(binding), ACCOUNT_EPOCH).await?;
    }
    tx.commit().await.map_err(|_| Failure::unavailable())
}

/// Whether the owner's session policy refuses this agent session's request.
/// Sessions are named as the agent names them (`x-memory-session-id`).
pub(super) async fn session_refuses(
    pool: &PgPool,
    scope: &Scope,
    session: &str,
    capture: bool,
) -> Result<bool, Failure> {
    let row: Option<Saved> = sqlx::query_as(&format!(
        "{SAVED} WHERE account_id=$1 AND level='session' AND binding_id=$2 AND session_id=$3"
    ))
    .bind(scope.tenant_id)
    .bind(scope.binding_id)
    .bind(session)
    .fetch_optional(pool)
    .await
    .map_err(|_| Failure::unavailable())?;
    let Some(row) = row else {
        return Ok(false);
    };
    let mode = rank(&row.mode).unwrap_or(2);
    Ok(if capture {
        mode < 2 || Pause::of(&row, OffsetDateTime::now_utc()).on
    } else {
        mode == 0
    })
}

// ---- Rules: never-capture paths, processing locations, sensitive memory -----

/// A never-capture pattern as the anchored POSIX expression the database
/// matches: `**` spans folders, `*` and `?` stay inside one, a leading `/`
/// anchors at the root, anything else may start at any folder, and a trailing
/// `/` covers everything below.
pub(in crate::memory) fn glob_regex(pattern: &str) -> Option<String> {
    let p = pattern.trim();
    if p.is_empty()
        || p.len() > 600
        || p != pattern
        || p.chars().any(char::is_control)
        || p.contains('\\')
        || p.split('/').any(|part| part == "..")
    {
        return None;
    }
    let anchored = p.starts_with('/');
    let body = p.trim_start_matches("./");
    let mut re = String::from(if anchored { "^" } else { "(^|/)" });
    let chars: Vec<char> = body.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '*' if chars.get(i + 1) == Some(&'*') => {
                if chars.get(i + 2) == Some(&'/') {
                    re.push_str("(.*/)?");
                    i += 3;
                } else {
                    re.push_str(".*");
                    i += 2;
                }
                continue;
            }
            '*' => re.push_str("[^/]*"),
            '?' => re.push_str("[^/]"),
            c if c.is_ascii_alphanumeric() || c == '/' || c == '_' || !c.is_ascii() => re.push(c),
            c => {
                re.push('\\');
                re.push(c);
            }
        }
        i += 1;
    }
    if body.ends_with('/') {
        re.push_str(".*");
    }
    re.push('$');
    Some(re)
}

/// Normalized as a client reports it: forward slashes, no leading `./`.
pub(in crate::memory) fn normalized_path(path: &str) -> String {
    let path = path.replace('\\', "/");
    path.trim_start_matches("./").to_owned()
}

async fn exclusions(
    tx: &mut Transaction<'static, Postgres>,
    tenant: Uuid,
    scope: Uuid,
) -> Result<Vec<String>, Failure> {
    sqlx::query_scalar("SELECT pattern FROM memory_document_exclusions WHERE tenant_id=$1 AND scope_id=$2 AND source_kind='path' AND match_kind='glob' ORDER BY pattern")
        .bind(tenant).bind(scope).fetch_all(&mut **tx).await.map_err(|_| Failure::unavailable())
}

async fn replace_exclusions(
    tx: &mut Transaction<'static, Postgres>,
    tenant: Uuid,
    scope: Uuid,
    wanted: &[String],
) -> Result<(), Failure> {
    let mut regexes = Vec::with_capacity(wanted.len());
    for pattern in wanted {
        regexes.push(glob_regex(pattern).ok_or_else(Failure::invalid)?);
    }
    sqlx::query("DELETE FROM memory_document_exclusions WHERE tenant_id=$1 AND scope_id=$2 AND source_kind='path' AND match_kind='glob' AND NOT pattern=ANY($3)")
        .bind(tenant).bind(scope).bind(wanted).execute(&mut **tx).await.map_err(|_| Failure::unavailable())?;
    sqlx::query("INSERT INTO memory_document_exclusions(tenant_id,scope_id,source_kind,match_kind,pattern,pattern_regex) SELECT $1,$2,'path','glob',p,r FROM unnest($3::text[],$4::text[]) AS t(p,r) ON CONFLICT DO NOTHING")
        .bind(tenant).bind(scope).bind(wanted).bind(&regexes).execute(&mut **tx).await.map_err(|_| Failure::unavailable())?;
    Ok(())
}

/// Whether a capture names a path the owner never wants captured, by any
/// path rule of the account or the project (glob, exact or prefix).
pub(in crate::memory) async fn path_excluded(
    tx: &mut Transaction<'static, Postgres>,
    scope: &Scope,
    paths: &[String],
) -> crate::memory::store::items::Result<bool> {
    if paths.is_empty() {
        return Ok(false);
    }
    let paths: Vec<String> = paths.iter().map(|p| normalized_path(p)).collect();
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_document_exclusions x, unnest($3::text[]) AS p(path) WHERE x.tenant_id=$1 AND x.scope_id=ANY($2) AND x.source_kind='path' AND ((x.match_kind='exact' AND x.pattern=p.path) OR (x.match_kind='prefix' AND starts_with(p.path,x.pattern)) OR (x.match_kind='glob' AND p.path ~ x.pattern_regex)))")
        .bind(scope.tenant_id).bind(vec![scope.tenant_id, scope.binding_id]).bind(&paths)
        .fetch_one(&mut **tx).await?)
}

fn locations(models: bool, cloud: bool) -> Vec<String> {
    LOCATIONS
        .iter()
        .filter(|l| (**l == "local" && models) || (**l == "cloud" && models && cloud))
        .map(|l| l.to_string())
        .collect()
}

/// A binding's processing locations are its model egress switches.
async fn egress(
    tx: &mut Transaction<'static, Postgres>,
    binding: Uuid,
) -> Result<Vec<String>, Failure> {
    let row: Option<(bool, bool)> = sqlx::query_as(
        "SELECT model_allowed,cloud_allowed FROM memory_job_egress WHERE binding_id=$1",
    )
    .bind(binding)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|_| Failure::unavailable())?;
    Ok(row.map_or_else(Vec::new, |(m, c)| locations(m, c)))
}

fn ceiling(account: Option<&Saved>) -> Vec<String> {
    account
        .and_then(|s| s.allowed_processing_locations.clone())
        .unwrap_or_else(|| LOCATIONS.iter().map(|l| l.to_string()).collect())
}

/// The account's limit on where any of its projects may process memory.
pub(in crate::memory) async fn location_ceiling(
    tx: &mut Transaction<'static, Postgres>,
    account: Uuid,
) -> crate::memory::store::items::Result<(bool, bool)> {
    let saved: Option<Option<Vec<String>>> = sqlx::query_scalar("SELECT allowed_processing_locations FROM memory_control_policies WHERE account_id=$1 AND level='account'")
        .bind(account).fetch_optional(&mut **tx).await?;
    let list = saved.flatten();
    Ok(list.map_or((true, true), |l| {
        (
            l.iter().any(|x| x == "local" || x == "cloud"),
            l.iter().any(|x| x == "cloud"),
        )
    }))
}

/// Whether the owner allows a sensitive memory to be used in every project.
pub(in crate::memory) async fn sensitive_promotion_allowed(
    tx: &mut Transaction<'static, Postgres>,
    scope: &Scope,
) -> crate::memory::store::items::Result<bool> {
    let rows: Vec<(String, Option<bool>)> = sqlx::query_as("SELECT level,promote_sensitive FROM memory_control_policies WHERE account_id=$1 AND ((level='account' AND binding_id IS NULL) OR (level='project' AND binding_id=$2))")
        .bind(scope.tenant_id).bind(scope.binding_id).fetch_all(&mut **tx).await?;
    let of = |level: &str| rows.iter().find(|r| r.0 == level).and_then(|r| r.1);
    Ok(of("account").unwrap_or(false) && of("project").unwrap_or(true))
}

// ---- GET and PUT /controls/policy --------------------------------------------

struct Ask {
    level: String,
    session: Option<String>,
}

fn ask(r: &Dispatch) -> Result<Ask, Failure> {
    let mut level = None;
    let mut session = None;
    if let Some(query) = r.query.as_deref().filter(|q| !q.is_empty()) {
        let url = reqwest::Url::parse(&format!("http://fixture.invalid/?{query}"))
            .map_err(|_| Failure::invalid())?;
        for (key, value) in url.query_pairs() {
            match key.as_ref() {
                "level" if level.is_none() => level = Some(value.into_owned()),
                "session_id" if session.is_none() => session = Some(value.into_owned()),
                _ => return Err(Failure::invalid()),
            }
        }
    }
    checked(level.unwrap_or_else(|| "project".into()), session)
}

fn checked(level: String, session: Option<String>) -> Result<Ask, Failure> {
    let valid_session =
        |s: &str| !s.is_empty() && s.len() <= 200 && s.bytes().all(|b| (33..=126).contains(&b));
    match (level.as_str(), &session) {
        ("account" | "project", None) => {}
        ("session", Some(s)) if valid_session(s) => {}
        _ => return Err(Failure::invalid()),
    }
    Ok(Ask { level, session })
}

fn locked(scope: &Scope) -> bool {
    scope.read_only
        || !scope
            .capabilities
            .iter()
            .any(|c| c == "memory.manage_policy")
}

async fn get_policy(a: &Authority, r: &Dispatch) -> Result<Value, Failure> {
    let ask = ask(r)?;
    let mut access = a
        .store
        .access(&r.scope, &r.fence, "memory.inspect", false)
        .await
        .map_err(failure)?;
    let view = view(a, &mut access, &ask).await?;
    access.commit().await.map_err(failure)?;
    Ok(view)
}

/// One level as the Capture & privacy screen reads it.
async fn view(a: &Authority, access: &mut Access, ask: &Ask) -> Result<Value, Failure> {
    let scope = access.scope.clone();
    let account = scope.tenant_id;
    let fixture = a.context.fixture();
    let now = OffsetDateTime::now_utc();
    let tx = &mut access.tx;
    let saved_account = load(tx, account, "account", None, None).await?;
    let parent = account_target(saved_account.as_ref(), now);
    let all_states = states(tx, account, fixture, None, false).await?;
    let this = all_states
        .iter()
        .find(|s| s.binding_id == scope.binding_id)
        .ok_or_else(Failure::unavailable)?;
    let this_state = (rank(&this.mode).unwrap_or(1), this.paused);
    let fence: (Vec<i64>, String, bool) =
        (this.policy_epochs.clone(), this.mode.clone(), this.paused);
    let project = load(tx, account, "project", Some(scope.binding_id), None).await?;
    let ceiling = ceiling(saved_account.as_ref());
    let account_rules = exclusions(tx, account, account).await?;
    let mut body = match ask.level.as_str() {
        "account" => {
            // Applied when every ready project holds what the policies make of it.
            let mut applied = true;
            for state in &all_states {
                let own = load(tx, account, "project", Some(state.binding_id), None).await?;
                let target = project_target(
                    saved_account.as_ref(),
                    own.as_ref(),
                    (rank(&state.mode).unwrap_or(1), state.paused),
                    now,
                );
                applied &= state.restore_ready
                    && (rank(&state.mode).unwrap_or(1), state.paused)
                        == (target.mode, target.pause.on);
            }
            let desired = saved_account.as_ref().map_or_else(
                || json!({"mode": "learn", "paused": false, "paused_until": null}),
                |s| json!({"mode": s.mode, "paused": s.paused, "paused_until": s.paused_until.map(crate::memory::store::items::formatted)}),
            );
            let mut effective = parent.pause.json();
            effective["mode"] = json!(mode_name(parent.mode));
            json!({
                "revision": saved_account.as_ref().map_or(0, |s| s.revision),
                "desired": desired,
                "effective": effective,
                "applied": applied,
                "exclusions": account_rules,
                "allowed_processing_locations": ceiling,
                "promote_sensitive": saved_account.as_ref().and_then(|s| s.promote_sensitive).unwrap_or(false),
            })
        }
        "project" => {
            let (mode, pause, until) =
                project_desire(saved_account.as_ref(), project.as_ref(), this_state);
            let target = project_target(saved_account.as_ref(), project.as_ref(), this_state, now);
            let mut desired = pause.json();
            desired["mode"] = json!(mode);
            desired["paused_until"] = json!(until.map(crate::memory::store::items::formatted));
            let own_mode = rank(&mode).unwrap_or(parent.mode);
            let restricted = parent.mode < own_mode || (parent.pause.on && !pause.on);
            let mut effective = target.pause.json();
            effective["mode"] = json!(mode_name(target.mode));
            json!({
                "revision": project.as_ref().map_or(0, |s| s.revision),
                "desired": desired,
                "effective": {"mode": this.mode, "paused": this.paused, "paused_until": effective["paused_until"]},
                "target": effective,
                "inherited": restricted.then(|| json!({"mode": mode_name(parent.mode), "paused": parent.pause.on, "paused_until": parent.pause.until.map(crate::memory::store::items::formatted), "from": "account"})),
                "applied": this.restore_ready && this_state == (target.mode, target.pause.on),
                "exclusions": exclusions(tx, account, scope.binding_id).await?,
                "inherited_exclusions": account_rules,
                "allowed_processing_locations": egress(tx, scope.binding_id).await?,
                "inherited_processing_locations": ceiling,
                "promote_sensitive": saved_account.as_ref().and_then(|s| s.promote_sensitive).unwrap_or(false)
                    && project.as_ref().and_then(|s| s.promote_sensitive).unwrap_or(true),
            })
        }
        _ => {
            let session = ask.session.as_deref();
            let own = load(tx, account, "session", Some(scope.binding_id), session).await?;
            let above = Target {
                mode: this_state.0,
                pause: project_target(saved_account.as_ref(), project.as_ref(), this_state, now)
                    .pause,
            };
            let target = session_target(above, own.as_ref(), now);
            let desired = own.as_ref().map_or_else(
                || json!({"mode": "inherit", "paused": false, "paused_until": null}),
                |s| json!({"mode": s.mode, "paused": s.paused, "paused_until": s.paused_until.map(crate::memory::store::items::formatted)}),
            );
            let own_mode = own
                .as_ref()
                .and_then(|s| rank(&s.mode))
                .unwrap_or(above.mode);
            let own_pause = own.as_ref().is_some_and(|s| Pause::of(s, now).on);
            let mut effective = target.pause.json();
            effective["mode"] = json!(mode_name(target.mode));
            json!({
                "revision": own.as_ref().map_or(0, |s| s.revision),
                "session_id": session,
                "desired": desired,
                "effective": effective,
                "inherited": (above.mode < own_mode || (above.pause.on && !own_pause)).then(|| json!({"mode": mode_name(above.mode), "paused": above.pause.on, "from": "project"})),
                // Checked live on every request that names the session.
                "applied": this.restore_ready,
                "exclusions": exclusions(tx, account, scope.binding_id).await?,
                "inherited_exclusions": account_rules,
                "allowed_processing_locations": egress(tx, scope.binding_id).await?,
            })
        }
    };
    let inventory = inventory(tx, &scope).await?;
    let applied = body["applied"] == true;
    body["application"] = json!(if !applied {
        "pending"
    } else if inventory.complete {
        "enforced"
    } else {
        "stale"
    });
    body["application_reason"] = json!(if !applied {
        Some("The server has not applied this policy to every project yet.".to_owned())
    } else {
        inventory.reason.clone()
    });
    body["contract_version"] = json!(CONTRACT);
    body["level"] = json!(ask.level);
    body["locked"] = json!(locked(&scope));
    body["diagnostic_content_consent"] = json!(false);
    body["coverage_complete"] = json!(inventory.complete);
    body["fence"] = json!({"policy_epochs": fence.0, "mode": fence.1, "paused": fence.2});
    if let Some(object) = body.as_object_mut() {
        object.remove("applied");
    }
    Ok(body)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    expected_revision: Value,
    level: String,
    #[serde(default)]
    session_id: Option<String>,
    mode: String,
    paused: bool,
    #[serde(default, with = "time::serde::rfc3339::option")]
    paused_until: Option<OffsetDateTime>,
    #[serde(default)]
    exclusions: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    allowed_processing_locations: Option<Option<Vec<String>>>,
    #[serde(default, deserialize_with = "present")]
    promote_sensitive: Option<Option<bool>>,
    #[serde(default)]
    diagnostic_content_consent: Option<bool>,
}
/// Absent keeps the saved value; `null` inherits.
fn present<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    serde::Deserialize::deserialize(d).map(Some)
}

fn revision_of(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|s| s.parse().ok()))
        .filter(|v| *v >= 0)
}

async fn put_policy(a: &Authority, r: &Dispatch) -> Result<(u16, Value), Failure> {
    if r.query.as_deref().is_some_and(|q| !q.is_empty()) {
        return Err(Failure::invalid());
    }
    let change: Change = serde_json::from_value(r.body.clone()).map_err(|_| Failure::invalid())?;
    let ask = checked(change.level.clone(), change.session_id.clone())?;
    let expected = revision_of(&change.expected_revision).ok_or_else(Failure::invalid)?;
    if r.expected_revision
        .as_deref()
        .is_some_and(|h| h.trim_matches('"') != expected.to_string())
    {
        return Err(Failure::changed());
    }
    let now = OffsetDateTime::now_utc();
    let mode_ok = match ask.level.as_str() {
        "account" => rank(&change.mode).is_some(),
        _ => change.mode == "inherit" || rank(&change.mode).is_some(),
    };
    if !mode_ok
        || (change.paused_until.is_some() && !change.paused)
        || change
            .paused_until
            .is_some_and(|end| end <= now || end > now + time::Duration::days(LONGEST_PAUSE_DAYS))
        || change.diagnostic_content_consent == Some(true)
        || change
            .exclusions
            .as_ref()
            .is_some_and(|e| e.len() > MAX_EXCLUSIONS || ask.level == "session")
        || (ask.level == "session"
            && (change.allowed_processing_locations.is_some()
                || change.promote_sensitive.is_some()))
        || change
            .allowed_processing_locations
            .as_ref()
            .and_then(Option::as_ref)
            .is_some_and(|l| {
                l.iter().any(|x| !LOCATIONS.contains(&x.as_str()))
                    || l.iter().collect::<std::collections::BTreeSet<_>>().len() != l.len()
            })
        || (ask.level == "account" && matches!(change.allowed_processing_locations, Some(None)))
        || (ask.level == "account" && matches!(change.promote_sensitive, Some(None)))
    {
        return Err(Failure::invalid());
    }
    if let Some(e) = &change.exclusions {
        if e.iter().any(|p| glob_regex(p).is_none())
            || e.iter().collect::<std::collections::BTreeSet<_>>().len() != e.len()
        {
            return Err(Failure::invalid());
        }
    }
    let scope = r.scope.clone();
    let account = scope.tenant_id;
    let fixture = a.context.fixture();
    let mut access = a
        .store
        .access(&scope, &r.fence, "memory.manage_policy", true)
        .await
        .map_err(failure)?;
    let tx = &mut access.tx;
    // One policy writer per account, so the revision check and the change agree.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,65065))")
        .bind(account.to_string())
        .execute(&mut **tx)
        .await
        .map_err(|_| Failure::unavailable())?;
    let binding = (ask.level != "account").then_some(scope.binding_id);
    let saved = load(tx, account, &ask.level, binding, ask.session.as_deref()).await?;
    if saved.as_ref().map_or(0, |s| s.revision) != expected {
        return Err(Failure::changed());
    }
    let account_saved = load(tx, account, "account", None, None).await?;
    let limit = ceiling(account_saved.as_ref());
    let locations = match &change.allowed_processing_locations {
        Some(value) => value.clone(),
        None => saved
            .as_ref()
            .and_then(|s| s.allowed_processing_locations.clone()),
    };
    // A project cannot open what the account closed.
    if ask.level == "project" {
        if let Some(wanted) = locations
            .as_ref()
            .filter(|_| change.allowed_processing_locations.is_some())
        {
            if wanted.iter().any(|l| !limit.contains(l)) {
                return Err(Failure::new(StatusCode::FORBIDDEN, "policy_denied"));
            }
        }
        if change.promote_sensitive == Some(Some(true))
            && !account_saved
                .as_ref()
                .and_then(|s| s.promote_sensitive)
                .unwrap_or(false)
        {
            return Err(Failure::new(StatusCode::FORBIDDEN, "policy_denied"));
        }
    }
    let promote_sensitive = match change.promote_sensitive {
        Some(value) => value,
        None => saved.as_ref().and_then(|s| s.promote_sensitive),
    };
    // The project's provisioned mode becomes its own wish before the account
    // first decides for it, so lifting an account restriction restores it.
    if ask.level == "account" && account_saved.is_none() {
        for state in states(tx, account, fixture, None, true).await? {
            if !state.restore_ready {
                continue;
            }
            sqlx::query("INSERT INTO memory_control_policies(account_id,level,binding_id,mode,paused,updated_by) VALUES($1,'project',$2,$3,$4,$5) ON CONFLICT DO NOTHING")
                .bind(account).bind(state.binding_id).bind(&state.mode).bind(state.paused).bind(scope.actor_id)
                .execute(&mut **tx).await.map_err(|_| Failure::unavailable())?;
        }
    }
    let paused_until = change.paused_until;
    sqlx::query("INSERT INTO memory_control_policies(account_id,level,binding_id,session_id,mode,paused,paused_until,allowed_processing_locations,promote_sensitive,updated_by) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) ON CONFLICT (account_id,level,coalesce(binding_id,'00000000-0000-0000-0000-000000000000'::uuid),coalesce(session_id,'')) DO UPDATE SET mode=excluded.mode,paused=excluded.paused,paused_until=excluded.paused_until,allowed_processing_locations=excluded.allowed_processing_locations,promote_sensitive=excluded.promote_sensitive,revision=memory_control_policies.revision+1,updated_at=clock_timestamp(),updated_by=excluded.updated_by")
        .bind(account).bind(&ask.level).bind(binding).bind(ask.session.as_deref())
        .bind(&change.mode).bind(change.paused).bind(paused_until)
        .bind(if ask.level == "project" { None } else { locations.clone() })
        .bind(promote_sensitive).bind(scope.actor_id)
        .execute(&mut **tx).await.map_err(|_| Failure::unavailable())?;
    match ask.level.as_str() {
        "account" => {
            if let Some(rules) = &change.exclusions {
                replace_exclusions(tx, account, account, rules).await?;
            }
            if let Some(Some(list)) = &change.allowed_processing_locations {
                let models = !list.is_empty();
                let cloud = list.iter().any(|l| l == "cloud");
                // Only closes: a project opens a location itself.
                sqlx::query("UPDATE memory_job_egress e SET model_allowed=e.model_allowed AND $2,cloud_allowed=e.cloud_allowed AND $3 FROM memory_facade_bindings b WHERE b.id=e.binding_id AND b.account_id=$1 AND ((e.model_allowed AND NOT $2) OR (e.cloud_allowed AND NOT $3))")
                    .bind(account).bind(models).bind(cloud)
                    .execute(&mut **tx).await.map_err(|_| Failure::unavailable())?;
            }
            apply_account(tx, account, fixture, None, ACCOUNT_EPOCH).await?;
        }
        "project" => {
            if let Some(rules) = &change.exclusions {
                replace_exclusions(tx, account, scope.binding_id, rules).await?;
            }
            if let Some(list) = &change.allowed_processing_locations {
                let list = list.clone().unwrap_or_else(|| limit.clone());
                let models = list.iter().any(|l| limit.contains(l));
                let cloud = list.iter().any(|l| l == "cloud") && limit.iter().any(|l| l == "cloud");
                sqlx::query("INSERT INTO memory_job_egress(binding_id,model_allowed,cloud_allowed) VALUES($1,$2,$3) ON CONFLICT(binding_id) DO UPDATE SET model_allowed=excluded.model_allowed,cloud_allowed=excluded.cloud_allowed WHERE (memory_job_egress.model_allowed,memory_job_egress.cloud_allowed) IS DISTINCT FROM (excluded.model_allowed,excluded.cloud_allowed)")
                    .bind(scope.binding_id).bind(models).bind(cloud)
                    .execute(&mut **tx).await.map_err(|_| Failure::unavailable())?;
            }
            apply_account(tx, account, fixture, Some(scope.binding_id), PROJECT_EPOCH).await?;
        }
        _ => bump(tx, account, fixture, Some(scope.binding_id), SESSION_EPOCH).await?,
    }
    let mut body = view(a, &mut access, &ask).await?;
    let current = sqlx::query_as::<_, (Vec<i64>, i64, i64, String, bool)>("SELECT policy_epochs,permission_revision,deletion_watermark,mode,paused FROM memory_item_store_state WHERE binding_id=$1")
        .bind(scope.binding_id).fetch_one(&mut *access.tx).await.map_err(|_| Failure::unavailable())?;
    body["fence"] = json!(Fence {
        policy_epochs: current.0,
        permission_revision: current.1,
        deletion_watermark: current.2,
        mode: match current.3.as_str() {
            "learn" => Mode::Learn,
            "off" => Mode::Off,
            _ => Mode::ReadOnly,
        },
        paused: current.4,
    });
    access.commit().await.map_err(failure)?;
    let status = if body["application"] == "pending" {
        202
    } else {
        200
    };
    Ok((status, body))
}

// ---- Connected computers -----------------------------------------------------

/// What the owner's page and capabilities say about connected computers.
pub(super) struct Inventory {
    pub rows: Vec<Coverage>,
    pub complete: bool,
    pub state: String,
    pub reason: Option<String>,
}

#[derive(sqlx::FromRow)]
struct Computer {
    id: Uuid,
    hostname: Option<String>,
    client_version: Option<String>,
    agents: Value,
    report_state: Option<String>,
    approved_at: Option<OffsetDateTime>,
    created_at: OffsetDateTime,
    reported_at: Option<OffsetDateTime>,
    last_seen_at: Option<OffsetDateTime>,
    last_capture_at: Option<OffsetDateTime>,
}
const COMPUTERS: &str = "SELECT id,hostname,client_version,agents,report_state,approved_at,created_at,reported_at,last_seen_at,last_capture_at FROM memory_host_credentials WHERE account_id=$1 AND revoked_at IS NULL AND expires_at>clock_timestamp() AND security_authority_current(security_generation)";

#[derive(sqlx::FromRow)]
struct AdeClient {
    host_id: Uuid,
    reported_at: Option<OffsetDateTime>,
    report: Option<Value>,
}
const ADE_CLIENTS: &str = "SELECT DISTINCT ON (host_id) host_id,reported_at,report FROM memory_clients WHERE binding_id=$1 AND NOT erased AND NOT revoked";

impl Computer {
    fn seen(&self) -> Option<OffsetDateTime> {
        self.last_seen_at.max(self.reported_at)
    }
    fn name(&self) -> String {
        self.hostname
            .clone()
            .unwrap_or_else(|| format!("Computer {}", &self.id.simple().to_string()[..8]))
    }
    fn state(&self, now: OffsetDateTime) -> &'static str {
        if self.approved_at.is_none() {
            "awaiting_approval"
        } else if matches!(self.report_state.as_deref(), Some("misconfigured")) {
            "needs_attention"
        } else if self
            .seen()
            .is_some_and(|t| t > now - time::Duration::days(FRESH_DAYS))
        {
            "connected"
        } else {
            "stale"
        }
    }
    fn agents(&self) -> Vec<String> {
        self.agents
            .as_object()
            .map(|m| {
                m.iter()
                    .filter(|(name, state)| {
                        matches!(name.as_str(), "claude" | "codex" | "muse" | "agy")
                            && state.as_str() == Some("healthy")
                    })
                    .map(|(name, _)| name.clone())
                    .collect()
            })
            .unwrap_or_default()
    }
}

fn ade_name(c: &AdeClient) -> String {
    c.report
        .as_ref()
        .and_then(|r| r["hostname"].as_str())
        .and_then(clean_hostname)
        .unwrap_or_else(|| format!("ADE host {}", &c.host_id.simple().to_string()[..8]))
}

/// EX-79: the agents' own built-in memory states an installer reported,
/// keeping only the agents and states this service knows; nothing when none.
pub(super) fn builtin_memory(value: &Value) -> Option<Value> {
    let kept: serde_json::Map<String, Value> = value
        .as_object()?
        .iter()
        .filter(|(name, state)| {
            matches!(name.as_str(), "claude" | "codex")
                && matches!(
                    state.as_str(),
                    Some("off" | "on" | "unknown_version" | "not_installed")
                )
        })
        .map(|(name, state)| (name.clone(), state.clone()))
        .collect();
    (!kept.is_empty()).then_some(Value::Object(kept))
}

/// A computer's name as its installer reported it, or nothing.
pub(super) fn clean_hostname(name: &str) -> Option<String> {
    let name = name.trim();
    (!name.is_empty()
        && name.len() <= 255
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)))
    .then(|| name.to_owned())
}

/// Coverage from the inventory: every approved computer of the account and
/// every ADE client of this project must have been heard from recently and
/// report a working install. Pending approval is not a gap: the service
/// refuses that computer until the owner approves it.
pub(super) async fn inventory(
    tx: &mut Transaction<'static, Postgres>,
    scope: &Scope,
) -> Result<Inventory, Failure> {
    let unavailable = |_| Failure::unavailable();
    let now = OffsetDateTime::now_utc();
    let computers: Vec<Computer> = sqlx::query_as(&format!(
        "{COMPUTERS} AND approved_at IS NOT NULL ORDER BY id LIMIT 512"
    ))
    .bind(scope.tenant_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let clients: Vec<AdeClient> = sqlx::query_as(&format!(
        "{ADE_CLIENTS} ORDER BY host_id,reported_at DESC NULLS LAST LIMIT 512"
    ))
    .bind(scope.binding_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let window = time::Duration::days(FRESH_DAYS);
    let mut rows = Vec::new();
    let mut gaps = Vec::new();
    for c in &computers {
        let state = match c.state(now) {
            "connected" => CoverageState::Verified,
            "needs_attention" => CoverageState::Failed,
            _ => CoverageState::Stale,
        };
        if state != CoverageState::Verified {
            gaps.push(match state {
                CoverageState::Failed => {
                    format!("{} reported a problem with its install.", c.name())
                }
                _ => format!(
                    "{} has not been heard from for {FRESH_DAYS} days.",
                    c.name()
                ),
            });
        }
        rows.push(Coverage {
            component_id: c.id,
            state,
            observed_policy_epochs: vec![],
            expires_at: c.seen().map_or(now, |t| t + window).unix_timestamp(),
        });
    }
    for c in &clients {
        let fresh = c.reported_at.is_some_and(|t| t > now - window);
        if !fresh {
            gaps.push(format!(
                "{} has not reported for {FRESH_DAYS} days.",
                ade_name(c)
            ));
        }
        rows.push(Coverage {
            component_id: c.host_id,
            state: if fresh {
                CoverageState::Verified
            } else {
                CoverageState::Stale
            },
            observed_policy_epochs: vec![],
            expires_at: c.reported_at.map_or(now, |t| t + window).unix_timestamp(),
        });
    }
    let complete = gaps.is_empty();
    let state = if rows.is_empty() {
        "No computers are connected; the server enforces every policy itself.".to_owned()
    } else if complete {
        format!("Verified on all {} connected computers.", rows.len())
    } else {
        format!(
            "Incomplete: {} of {} connected computers are not verified.",
            gaps.len(),
            rows.len()
        )
    };
    Ok(Inventory {
        rows,
        complete,
        state,
        reason: gaps.into_iter().next(),
    })
}

fn cursor_of(r: &Dispatch) -> Result<(Option<Uuid>, i64), Failure> {
    let mut cursor = None;
    let mut limit = HOST_PAGE;
    if let Some(query) = r.query.as_deref().filter(|q| !q.is_empty()) {
        let url = reqwest::Url::parse(&format!("http://fixture.invalid/?{query}"))
            .map_err(|_| Failure::invalid())?;
        for (key, value) in url.query_pairs() {
            match key.as_ref() {
                "limit" => {
                    limit = value
                        .parse()
                        .ok()
                        .filter(|l| (1..=HOST_PAGE).contains(l))
                        .ok_or_else(Failure::invalid)?
                }
                "cursor" => cursor = Some(Uuid::parse_str(&value).map_err(|_| Failure::invalid())?),
                _ => return Err(Failure::invalid()),
            }
        }
    }
    Ok((cursor, limit))
}

fn at(t: Option<OffsetDateTime>) -> Value {
    json!(t.map(crate::memory::store::items::formatted))
}

fn computer_json(c: &Computer, now: OffsetDateTime, manage: bool) -> Value {
    let state = c.state(now);
    let mut actions = vec![];
    if manage {
        if state == "awaiting_approval" {
            actions.push("approve");
        }
        actions.push("disconnect");
    }
    json!({
        "host": {"id": c.id, "hostname": c.name()},
        "kind": "computer",
        "daemon": {"capabilities": []},
        "agents": c.agents(),
        "builtin_memory": builtin_memory(&c.agents["builtin_memory"]),
        "client_version": c.client_version,
        "state": state,
        "approved": c.approved_at.is_some(),
        "connected_at": at(Some(c.created_at)),
        "reported_at": at(c.reported_at),
        "last_seen_at": at(c.last_seen_at),
        "last_capture_at": at(c.last_capture_at),
        "allowed_actions": actions,
    })
}

/// `GET /hosts`: the account's computers and this project's ADE clients, by id.
async fn list_hosts(a: &Authority, r: &Dispatch) -> Result<Value, Failure> {
    let (cursor, limit) = cursor_of(r)?;
    let mut access = a
        .store
        .access(&r.scope, &r.fence, "memory.manage_clients", false)
        .await
        .map_err(failure)?;
    let unavailable = |_| Failure::unavailable();
    let tx = &mut access.tx;
    let now = OffsetDateTime::now_utc();
    let manage = !r.scope.read_only;
    let computers: Vec<Computer> = sqlx::query_as(&format!(
        "{COMPUTERS} AND ($2::uuid IS NULL OR id>$2) ORDER BY id LIMIT $3"
    ))
    .bind(r.scope.tenant_id)
    .bind(cursor)
    .bind(limit + 1)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let clients: Vec<AdeClient> = sqlx::query_as(&format!("SELECT * FROM ({ADE_CLIENTS} ORDER BY host_id,reported_at DESC NULLS LAST) c WHERE ($2::uuid IS NULL OR host_id>$2) ORDER BY host_id LIMIT $3"))
        .bind(r.scope.binding_id).bind(cursor).bind(limit + 1).fetch_all(&mut **tx).await.map_err(unavailable)?;
    let mut items: Vec<(Uuid, Value)> = computers
        .iter()
        .map(|c| (c.id, computer_json(c, now, manage)))
        .chain(clients.iter().map(|c| {
            let fresh = c
                .reported_at
                .is_some_and(|t| t > now - time::Duration::days(FRESH_DAYS));
            (
                c.host_id,
                json!({
                    "host": {"id": c.host_id, "hostname": ade_name(c)},
                    "kind": "ade",
                    "daemon": {"capabilities": c.report.as_ref().and_then(|r| r["capabilities"].as_array().cloned()).unwrap_or_default()},
                    "agents": [],
                    "builtin_memory": null,
                    "client_version": c.report.as_ref().and_then(|r| r["bundle_revision"].as_str().map(str::to_owned)),
                    "state": if fresh { "connected" } else { "stale" },
                    "approved": true,
                    "reported_at": at(c.reported_at),
                    "last_seen_at": at(c.reported_at),
                    "last_capture_at": null,
                    "allowed_actions": [],
                }),
            )
        }))
        .collect();
    items.sort_by_key(|(id, _)| *id);
    let more = items.len() as i64 > limit;
    items.truncate(limit as usize);
    let next = more
        .then(|| items.last().map(|(id, _)| id.to_string()))
        .flatten();
    let inventory = inventory(tx, &r.scope).await?;
    access.commit().await.map_err(failure)?;
    Ok(json!({
        "contract_version": CONTRACT,
        "items": items.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
        "next_cursor": next,
        "coverage_complete": inventory.complete,
        "coverage_state": inventory.state,
        "coverage_reason": inventory.reason,
    }))
}

/// `POST /hosts/{id}/approve` lets a computer that redeemed a Connected agents
/// install code act; `POST /hosts/{id}/disconnect` revokes its credential.
async fn host_action(a: &Authority, r: &Dispatch, approve: bool) -> Result<Value, Failure> {
    if !r.body.is_null() && r.body.as_object().is_none_or(|o| !o.is_empty()) {
        return Err(Failure::invalid());
    }
    let id = r
        .path
        .strip_prefix("/api/memory/v1/hosts/")
        .and_then(|rest| rest.split('/').next())
        .and_then(|id| Uuid::parse_str(id).ok())
        .ok_or_else(|| Failure::new(StatusCode::NOT_FOUND, "not_found"))?;
    let mut access = a
        .store
        .access(&r.scope, &r.fence, "memory.manage_clients", true)
        .await
        .map_err(failure)?;
    let tx = &mut access.tx;
    let sql = if approve {
        "UPDATE memory_host_credentials SET approved_at=clock_timestamp() WHERE id=$1 AND account_id=$2 AND approved_at IS NULL AND revoked_at IS NULL AND expires_at>clock_timestamp()"
    } else {
        "UPDATE memory_host_credentials SET revoked_at=clock_timestamp() WHERE id=$1 AND account_id=$2 AND revoked_at IS NULL"
    };
    let changed = sqlx::query(sql)
        .bind(id)
        .bind(r.scope.tenant_id)
        .execute(&mut **tx)
        .await
        .map_err(|_| Failure::unavailable())?
        .rows_affected();
    if changed == 0 {
        return Err(Failure::new(StatusCode::NOT_FOUND, "not_found"));
    }
    let computer: Option<Computer> = sqlx::query_as(&format!("{COMPUTERS} AND id=$2"))
        .bind(r.scope.tenant_id)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|_| Failure::unavailable())?;
    access.commit().await.map_err(failure)?;
    tracing::info!(credential = %id, approve, "connected computer changed by its owner");
    Ok(match computer {
        Some(c) => {
            json!({"contract_version": CONTRACT, "item": computer_json(&c, OffsetDateTime::now_utc(), true)})
        }
        None => json!({"contract_version": CONTRACT, "item": null, "disconnected": id}),
    })
}

impl Authority {
    /// `GET /controls/capabilities` for the owner's pages and the agent
    /// listener: the negotiated capabilities plus coverage from the inventory.
    pub(super) async fn controls_capabilities(
        &self,
        scope: Scope,
        fence: Fence,
    ) -> Result<Value, Failure> {
        let mut caps = self.capabilities(scope.clone(), fence.clone()).await?;
        let mut access = self
            .store
            .access(
                &scope,
                &fence,
                scope.capabilities.first().ok_or_else(Failure::denied)?,
                false,
            )
            .await
            .map_err(failure)?;
        let inventory = inventory(&mut access.tx, &scope).await?;
        access.commit().await.map_err(failure)?;
        caps.coverage = inventory.rows;
        let mut body = serde_json::to_value(caps).map_err(|_| Failure::unavailable())?;
        body["coverage_complete"] = json!(inventory.complete);
        body["state"] = json!(inventory.state);
        body["reason"] = json!(inventory.reason);
        Ok(body)
    }
}
