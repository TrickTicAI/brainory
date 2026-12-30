//! EX-10 native host credential for agent sessions started outside the ADE.
//!
//! One credential per host home names exactly one account. Each request names
//! its scope in `X-Memory-Scope` (`global_user` or `project:<repository>`); the
//! service selects that account's one binding and acts with a per-binding
//! agent grant issued to this credential, never the owner grant. Requests then
//! run through the normal facade routes, catalog and native operations. Unlike
//! the EX-07 front door this is a native route and survives its retirement.
use super::*;
use crate::memory::candidates::{timing as write_timing, HostAttestation, HostPromotion};
use crate::memory::capture::{AttestedSource, Capture};
use crate::memory::local_sync::{HostRoot, LocalSync, INGRESS_CAPABILITY};
use crate::memory::providers::registry::defaults;
use axum::extract::Path;
use memory_protocol::memory::{
    capture::{Boundary, Receipt, VERSION},
    integration::Observation,
};
use sha2::{Digest, Sha256};

pub(super) const SCOPE_HEADER: &str = "x-memory-scope";
/// The operations an enrolled agent may hold (as `clients/credentials.rs`),
/// limited by the binding's owner grant. Global memory is writable here.
const AGENT_CAPABILITIES: &[&str] = &[
    "recall",
    "remember",
    "correct",
    "forget",
    "memory.mark_useful",
    "memory.request_promotion",
    "memory.promotion_status",
    "memory.execute_promotion",
];
const AGENT_SENSITIVITIES: &[&str] = &["normal", "internal"];
/// Hosts verify the bundle against this bound before writing or running it.
pub(super) const MAX_BUNDLE_BYTES: usize = 2 * 1024 * 1024;

pub(super) fn routes(router: Router<Authority>) -> Router<Authority> {
    router
        .route("/api/memory/v1/host/handoff", post(handoff))
        .route("/api/memory/v1/host/write", post(write))
        .route("/api/memory/v1/host/client-bundle", get(manifest))
        .route("/api/memory/v1/host/client-bundle/{digest}", get(bundle))
        .route("/api/memory/v1/host/install.py", get(install_script))
        .route("/api/memory/v1/host/install-code", post(install_code))
        .route("/api/memory/v1/host/install-report", post(install_report))
        .route("/api/memory/v1/host/approval", get(approval))
        .route(
            "/api/memory/v1/host/local-sync/roots",
            get(local_sync).post(local_sync),
        )
        .route("/api/memory/v1/host/local-sync/paths", post(local_sync))
        .route("/api/memory/v1/host/local-sync/admission", post(local_sync))
        .route("/api/memory/v1/host/local-sync/apply", post(local_sync))
}

/// Which of a host credential's per-binding grants a request acts with.
#[derive(Clone, Copy, PartialEq)]
enum Purpose {
    /// Recall, saves, capture: the enrolled agent operations.
    Agent,
    /// EX-15: local memory-file ingress, only once the owner authorized this
    /// credential for it (`memory-provision.py authorize-host-local-sync`).
    LocalSync,
}

#[derive(Debug, PartialEq)]
enum HostScope {
    Global,
    Project(String),
}
impl HostScope {
    fn parse(headers: &HeaderMap) -> Result<Self, Failure> {
        let value = headers
            .get(SCOPE_HEADER)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(Failure::denied)?;
        match value.split_once(':') {
            None if value == "global_user" => Ok(Self::Global),
            Some(("project", id))
                if !id.is_empty()
                    && id.len() <= 200
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) =>
            {
                Ok(Self::Project(id.into()))
            }
            _ => Err(Failure::invalid()),
        }
    }
}

fn digest(parts: &[&[u8]]) -> [u8; 32] {
    let mut h = Sha256::new();
    for p in parts {
        h.update((p.len() as u64).to_be_bytes());
        h.update(p);
    }
    h.finalize().into()
}
fn derived(owner: Uuid, kind: &str, key: &str) -> Uuid {
    let d = digest(&[
        b"memory-host-v1",
        owner.as_bytes(),
        kind.as_bytes(),
        key.as_bytes(),
    ]);
    let mut b: [u8; 16] = d[..16].try_into().expect("16 bytes");
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    Uuid::from_bytes(b)
}

/// Resolve explicit host invocation evidence with exactly the capture namespace.
/// Headers convey provenance, never grant authority or select another actor.
pub(super) fn recall_session(
    headers: &HeaderMap,
    binding: Uuid,
    body: &mut Value,
) -> Result<(), Failure> {
    let args = match body["method"].as_str() {
        Some("tools/call") if body["params"]["name"] == "recall" => {
            &mut body["params"]["arguments"]
        }
        Some("recall") => &mut body["params"],
        _ => return Ok(()),
    };
    apply_session(headers, binding, args)
}

pub(super) fn apply_session(
    headers: &HeaderMap,
    binding: Uuid,
    args: &mut Value,
) -> Result<(), Failure> {
    let agent = headers.get("x-memory-session-agent");
    let session = headers.get("x-memory-session-id");
    if agent.is_none() && session.is_none() {
        return Ok(());
    }
    let agent = agent
        .and_then(|v| v.to_str().ok())
        .ok_or_else(Failure::invalid)?;
    let session = session
        .and_then(|v| v.to_str().ok())
        .ok_or_else(Failure::invalid)?;
    if !["claude", "codex", "muse", "agy"].contains(&agent)
        || session.is_empty()
        || session.len() > 200
        || !session.bytes().all(|b| (33..=126).contains(&b))
    {
        return Err(Failure::invalid());
    }
    let id = json!(derived(binding, "session", &format!("{agent}:{session}")));
    let args = args.as_object_mut().ok_or_else(Failure::invalid)?;
    if args
        .get("session_id")
        .is_some_and(|old| !old.is_null() && old != &id)
    {
        return Err(Failure::invalid());
    }
    args.insert("session_id".into(), id);
    Ok(())
}

/// The global binding a new project copies: upstream owner, owner grant
/// capabilities, sensitivities and expiry, store mode and pause.
type Template = (
    String,
    Vec<String>,
    Vec<String>,
    time::OffsetDateTime,
    String,
    bool,
);

/// `memory-provision.py`'s `stable()`: UUIDv5 over the compact JSON array.
pub(super) fn stable(parts: &[&str]) -> Uuid {
    let namespace = Uuid::parse_str("5b0f6b5e-8f0c-4d0e-9a51-6c1d2f3e4a70").expect("namespace");
    let mut digest = sha1::Sha1::new();
    sha1::Digest::update(&mut digest, namespace.as_bytes());
    sha1::Digest::update(&mut digest, serde_json::to_vec(parts).expect("json"));
    let mut b: [u8; 16] = sha1::Digest::finalize(digest)[..16]
        .try_into()
        .expect("16 bytes");
    b[6] = (b[6] & 0x0f) | 0x50;
    b[8] = (b[8] & 0x3f) | 0x80;
    Uuid::from_bytes(b)
}

/// The connection of a sign-in (EX-295). Its steps ask one after the other, so
/// they share one. Each is still a statement of its own and sees everything
/// committed before it: there is no transaction around them.
pub(super) struct SignIn {
    pool: PgPool,
    connection: Option<sqlx::pool::PoolConnection<sqlx::Postgres>>,
}
impl SignIn {
    pub(super) fn new(pool: &PgPool) -> Self {
        Self {
            pool: pool.clone(),
            connection: None,
        }
    }
    pub(super) async fn connection(&mut self) -> Result<&mut sqlx::PgConnection, Failure> {
        if self.connection.is_none() {
            let connection = self.pool.acquire().await;
            self.connection = Some(connection.map_err(|_| Failure::unavailable())?);
        }
        Ok(self.connection.as_mut().expect("just taken"))
    }
    /// Before work that takes a connection of its own: whoever holds one while
    /// waiting for a second can wait forever.
    fn put_back(&mut self) {
        self.connection = None;
    }
    /// The transaction of the check that follows the sign-in.
    pub(super) async fn begin(
        self,
    ) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, sqlx::Error> {
        match self.connection {
            Some(connection) => sqlx::Transaction::begin(connection, None).await,
            None => self.pool.begin().await,
        }
    }
}

/// Tests write between two steps of a sign-in, without sleeps.
pub(super) async fn step(_name: &'static str) {
    #[cfg(test)]
    if let Ok(step) = STEP.try_with(Clone::clone) {
        step(_name).await;
    }
}
#[cfg(test)]
pub(super) type Step = std::sync::Arc<
    dyn Fn(&'static str) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
        + Send
        + Sync,
>;
#[cfg(test)]
tokio::task_local! { pub(super) static STEP: Step; }

async fn host_owners(
    signin: &mut SignIn,
    account: Uuid,
    kind: &str,
    project: &str,
) -> Result<Vec<(Uuid, Vec<String>, Vec<String>, bool)>, Failure> {
    sqlx::query_as("SELECT b.id,g.capabilities,g.sensitivities,g.read_only FROM memory_facade_bindings b JOIN memory_facade_grants g ON g.binding_id=b.id AND g.actor_kind='owner' AND g.revoked_at IS NULL WHERE b.account_id=$1 AND b.revoked_at IS NULL AND b.scope_type=$2 AND ($2='global_user' OR b.upstream_project_id=$3) LIMIT 2")
        .bind(account)
        .bind(kind)
        .bind(project)
        .fetch_all(signin.connection().await?)
        .await
        .map_err(|_| Failure::unavailable())
}

impl Authority {
    /// The host credential's agent grant on the binding its scope selects, as
    /// `(credential, grant)`. Only a serving process accepts host credentials.
    pub(super) async fn host_grant_on(
        &self,
        signin: &mut SignIn,
        token_hash: &str,
        headers: &HeaderMap,
    ) -> Result<Option<(Uuid, Uuid)>, Failure> {
        self.host_grant_for(signin, token_hash, headers, Purpose::Agent)
            .await
    }
    #[cfg(test)]
    pub(super) async fn host_grant(
        &self,
        token_hash: &str,
        headers: &HeaderMap,
    ) -> Result<Option<(Uuid, Uuid)>, Failure> {
        self.host_grant_on(&mut SignIn::new(&self.pool), token_hash, headers)
            .await
    }

    async fn host_grant_for(
        &self,
        signin: &mut SignIn,
        token_hash: &str,
        headers: &HeaderMap,
        purpose: Purpose,
    ) -> Result<Option<(Uuid, Uuid)>, Failure> {
        if !self.context.is_serving() {
            return Err(Failure::denied());
        }
        let scope = HostScope::parse(headers)?;
        let row: Option<(Uuid, Uuid, time::OffsetDateTime, Option<time::OffsetDateTime>, bool)> = sqlx::query_as("SELECT c.id,c.account_id,c.expires_at,c.local_sync_authorized_at,c.approved_at IS NOT NULL FROM memory_host_credentials c JOIN memory_facade_accounts a ON a.id=c.account_id WHERE c.token_hash=$1 AND c.revoked_at IS NULL AND c.expires_at>clock_timestamp() AND security_authority_current(c.security_generation) AND a.revoked_at IS NULL")
            .bind(token_hash)
            .fetch_optional(signin.connection().await?)
            .await
            .map_err(|_| Failure::unavailable())?;
        let Some((credential, account, expires, local_sync, approved)) = row else {
            return Ok(None);
        };
        // EX-65: a computer connected from Connected agents acts only once
        // its owner approved it there.
        if !approved {
            return Err(Failure::new(StatusCode::FORBIDDEN, "approval_required"));
        }
        step("credential").await;
        // When this computer was last heard from, at most once a minute.
        sqlx::query("UPDATE memory_host_credentials SET last_seen_at=clock_timestamp() WHERE id=$1 AND (last_seen_at IS NULL OR last_seen_at<clock_timestamp()-interval '1 minute')")
            .bind(credential)
            .execute(signin.connection().await?)
            .await
            .map_err(|_| Failure::unavailable())?;
        if purpose == Purpose::LocalSync && local_sync.is_none() {
            return Err(Failure::denied());
        }
        let (kind, project) = match &scope {
            HostScope::Global => ("global_user", ""),
            HostScope::Project(id) => ("project", id.as_str()),
        };
        // Exactly one live binding with its owner grant, which bounds the
        // agent grant; an ambiguous scope selects nothing. A repository this
        // account has never used gets its project binding on first use.
        let mut owners = host_owners(signin, account, kind, project).await?;
        if owners.is_empty() && kind == "project" {
            signin.put_back();
            self.auto_project(account, project).await?;
            owners = host_owners(signin, account, kind, project).await?;
        }
        let [(binding, owner_caps, owner_sens, read_only)] = owners.as_slice() else {
            return Err(Failure::denied());
        };
        step("owner").await;
        let caps: Vec<&str> = match purpose {
            Purpose::Agent => AGENT_CAPABILITIES
                .iter()
                .copied()
                .filter(|c| owner_caps.iter().any(|o| o == c))
                .collect(),
            // As the ADE's owner-authorized ingress credential: `remember`
            // and local sync, bounded by the binding's owner grant.
            Purpose::LocalSync if owner_caps.iter().any(|o| o == "remember") => {
                vec!["remember", INGRESS_CAPABILITY]
            }
            Purpose::LocalSync => return Err(Failure::denied()),
        };
        let sens: Vec<&str> = AGENT_SENSITIVITIES
            .iter()
            .copied()
            .filter(|s| owner_sens.iter().any(|o| o == s))
            .collect();
        if (purpose == Purpose::Agent && !caps.contains(&"recall")) || sens.is_empty() {
            return Err(Failure::denied());
        }
        // Issued once per (credential, binding, purpose) with derived
        // identities; the stored hash is not a bearer secret, so only this
        // credential reaches it, and a local-sync grant only while the owner's
        // authorization (checked above on every request) stands.
        let (grant, actor, kind) = match purpose {
            Purpose::LocalSync => (
                derived(credential, "local-sync-grant", &binding.to_string()),
                derived(credential, "local-sync-actor", ""),
                "local_sync",
            ),
            Purpose::Agent => (
                derived(credential, "grant", &binding.to_string()),
                derived(credential, "actor", ""),
                "agent",
            ),
        };
        const LINKED: &str = "SELECT EXISTS(SELECT 1 FROM memory_host_grants WHERE host_credential_id=$1 AND binding_id=$2 AND grant_id=$3)";
        // Both inserts below do nothing once the link is there: it names its
        // grant with a foreign key, and neither refreshes an existing row.
        let known: bool = sqlx::query_scalar(LINKED)
            .bind(credential)
            .bind(binding)
            .bind(grant)
            .fetch_one(signin.connection().await?)
            .await
            .map_err(|_| Failure::unavailable())?;
        if known {
            step("link").await;
            return Ok(Some((credential, grant)));
        }
        step("unlinked").await;
        let mut tx = sqlx::Connection::begin(signin.connection().await?)
            .await
            .map_err(|_| Failure::unavailable())?;
        // Concurrent issuance can collide on token_hash, credential_id or
        // (binding_id, actor_id) as well as id. Handle every unique index so
        // all callers reuse the same grant rather than surfacing a 503.
        sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,token_hash,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'agent',$4,$1,$5,$6,$7,$8) ON CONFLICT DO NOTHING")
            .bind(grant).bind(binding).bind(actor).bind(format!("host-grant:{grant}"))
            .bind(&caps).bind(&sens).bind(read_only).bind(expires)
            .execute(&mut *tx).await.map_err(|_| Failure::unavailable())?;
        sqlx::query("INSERT INTO memory_host_grants(host_credential_id,binding_id,grant_id,purpose) VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING")
            .bind(credential).bind(binding).bind(grant).bind(kind)
            .execute(&mut *tx).await.map_err(|_| Failure::unavailable())?;
        let linked: bool = sqlx::query_scalar(LINKED)
            .bind(credential)
            .bind(binding)
            .bind(grant)
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| Failure::unavailable())?;
        tx.commit().await.map_err(|_| Failure::unavailable())?;
        if !linked {
            return Err(Failure::denied());
        }
        step("link").await;
        Ok(Some((credential, grant)))
    }

    /// EX-18: the first use of an unknown repository by this account's host
    /// credential creates its project binding, set up like the account's
    /// global binding (store mode, owner grant, spend policy, model egress)
    /// and on the account's model defaults. Identities are the ones
    /// `memory-provision.py` derives, so concurrent first uses converge on one
    /// binding, and a project the account revoked is never recreated. An account
    /// without a live, open global binding gets nothing.
    async fn auto_project(&self, account: Uuid, project: &str) -> Result<(), Failure> {
        let unavailable = |_| Failure::unavailable();
        let mut tx = self.pool.begin().await.map_err(unavailable)?;
        let template: Vec<Template> = sqlx::query_as("SELECT a.upstream_owner_id,g.capabilities,g.sensitivities,g.expires_at,s.mode,s.paused FROM memory_facade_accounts a JOIN memory_facade_bindings b ON b.account_id=a.id AND b.scope_type='global_user' AND b.revoked_at IS NULL JOIN memory_item_store_state s ON s.binding_id=b.id AND NOT s.fixture_only AND s.restore_ready JOIN memory_facade_grants g ON g.binding_id=b.id AND g.actor_kind='owner' AND g.revoked_at IS NULL AND g.expires_at>clock_timestamp() WHERE a.id=$1 AND a.revoked_at IS NULL LIMIT 2")
            .bind(account).fetch_all(&mut *tx).await.map_err(unavailable)?;
        let [(owner, caps, sens, expires, mode, paused)] = template.as_slice() else {
            return Ok(());
        };
        let owner = owner.as_str();
        let binding = stable(&["binding", owner, "project", project]);
        // Only a project the account never had: a revoked one stays revoked.
        let created = sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) SELECT $1,$2,$3,'project',$4 WHERE NOT EXISTS(SELECT 1 FROM memory_facade_bindings WHERE account_id=$2 AND scope_type='project' AND upstream_project_id=$4) ON CONFLICT DO NOTHING")
            .bind(binding).bind(account).bind(stable(&["repository", owner, project])).bind(project)
            .execute(&mut *tx).await.map_err(unavailable)?;
        if created.rows_affected() == 0 {
            return Ok(());
        }
        sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode,paused) VALUES($1,false,ARRAY[1,1,1],1,true,$2,$3)")
            .bind(binding).bind(mode).bind(paused).execute(&mut *tx).await.map_err(unavailable)?;
        let grant = stable(&["owner-grant", binding.to_string().as_str()]);
        sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$1,$4,$5,false,$6)")
            .bind(grant).bind(binding).bind(stable(&["owner-actor", owner])).bind(caps).bind(sens).bind(expires)
            .execute(&mut *tx).await.map_err(unavailable)?;
        defaults::adopt_template(&mut tx, account, binding)
            .await
            .map_err(unavailable)?;
        defaults::follow(&mut tx, account, binding)
            .await
            .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        // EX-65: the new project follows the account's capture policy.
        super::controls::adopt(&self.pool, binding).await
    }

    async fn host_execute(
        &self,
        scope: &Scope,
        fence: &Fence,
        path: &str,
        body: Value,
        key: Option<String>,
    ) -> Result<DispatchReply, Failure> {
        self.execute(Dispatch {
            contract_version: ADAPTER_VERSION.into(),
            request_id: Uuid::new_v4(),
            scope: scope.clone(),
            fence: fence.clone(),
            method: "POST".into(),
            path: path.into(),
            query: None,
            body,
            idempotency_key: key,
            expected_revision: None,
            stream_cursor: None,
        })
        .await
    }

    /// The host's local-sync grant on the binding its scope selects.
    async fn host_local_principal(
        &self,
        headers: &HeaderMap,
    ) -> Result<ResolvedPrincipal, Failure> {
        let hash = crate::auth::hash_secret(bearer(headers)?);
        let mut signin = SignIn::new(&self.pool);
        let (credential_id, grant_id) = self
            .host_grant_for(&mut signin, &hash, headers, Purpose::LocalSync)
            .await?
            .ok_or_else(Failure::denied)?;
        let (scope, fence) = self.grant_principal_on(&mut signin, grant_id).await?;
        self.recheck_on(signin, &scope, &fence).await?;
        Ok(ResolvedPrincipal {
            credential_class: CredentialClass::Agent,
            credential_id,
            grant_id,
            scope,
            fence,
        })
    }

    /// Normal principal resolution, restricted to host credentials.
    async fn host_principal(&self, headers: &HeaderMap) -> Result<ResolvedPrincipal, Failure> {
        if !headers.contains_key(SCOPE_HEADER) {
            return Err(Failure::denied());
        }
        self.principal(headers, false).await
    }
}

// ---- Saving ----------------------------------------------------------------

/// `remember`, `correct` and `forget` for project and global memory under the
/// host's agent grant, through EX-08's engine write for host credentials
/// (never the owner grant). The attestation comes from the authenticated
/// credential; only the agent name, from a fixed set, comes from the request.
async fn write(State(a): State<Authority>, headers: HeaderMap, bytes: Bytes) -> Response {
    let started = tokio::time::Instant::now();
    let run = async {
        let principal = a.host_principal(&headers).await?;
        let principal_ms = started.elapsed().as_micros() as f64 / 1000.0;
        if bytes.len() > 256 * 1024 {
            return Err(Failure::invalid());
        }
        let body: Value = serde_json::from_slice(&bytes).map_err(|_| Failure::invalid())?;
        let tool = body["tool"].as_str().ok_or_else(Failure::invalid)?;
        let promotion = match body["promotion"].as_str() {
            None | Some("write_time") => HostPromotion::WriteTime,
            Some("judge") => HostPromotion::Judge,
            _ => return Err(Failure::invalid()),
        };
        let agent = body["agent"].as_str().unwrap_or("claude");
        if !["claude", "codex", "muse", "agy"].contains(&agent) {
            return Err(Failure::invalid());
        }
        let key = headers
            .get("idempotency-key")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(Failure::invalid)?;
        let attested = HostAttestation {
            credential_id: principal.credential_id,
            agent: agent.into(),
        };
        let (reply, timing) = write_timing::capture(a.store.host_write(
            &principal.scope,
            &principal.fence,
            key,
            tool,
            &body["arguments"],
            promotion,
            &attested,
        ))
        .await;
        // EX-160: fixed names and durations only; no ids, keys or content.
        let outcome = match &reply {
            Ok(v) => v[tool]["status"]
                .as_str()
                .filter(|s| {
                    [
                        "accepted",
                        "candidate",
                        "archived",
                        "rejected",
                        "promoted",
                        "merged",
                    ]
                    .contains(s)
                })
                .unwrap_or("ok")
                .to_owned(),
            Err(e) => format!("error_{}", failure_code(e)),
        };
        write_timing::log(json!({"route":"host_write","tool":tool,
            "promotion":if promotion == HostPromotion::WriteTime { "write_time" } else { "judge" },
            "outcome":outcome,"principal_ms":principal_ms,"timing":timing}));
        let reply = reply.map_err(failure)?;
        a.recheck(&principal.scope, &principal.fence).await?;
        Ok((reply, timing))
    };
    match run.await {
        Ok((v, timing)) => {
            let mut response = Json(v).into_response();
            if let Ok(value) = header::HeaderValue::from_str(&write_timing::server_timing(&timing))
            {
                response.headers_mut().insert("server-timing", value);
            }
            response
        }
        Err(f) => f.into_response(),
    }
}

/// A fixed, content-free label for the write-timing log.
fn failure_code(e: &crate::memory::store::items::Error) -> &'static str {
    use crate::memory::store::items::Error as E;
    match e {
        E::Denied => "denied",
        E::NotFound => "not_found",
        E::Conflict => "conflict",
        E::Invalid => "invalid",
        E::SecretProhibited => "secret_prohibited",
        E::Unavailable => "unavailable",
        _ => "other",
    }
}

// ---- Session capture ------------------------------------------------------

/// A session's span as the native client parsed it from its own transcript.
/// The session source is registered under the selected binding (stable per
/// session), a fresh boundary pair admits one span, and the handoff runs
/// through the catalog. The session applies to the whole binding (project or
/// global), as Metrix capture did; a global binding names the nil repository.
async fn handoff(State(a): State<Authority>, headers: HeaderMap, bytes: Bytes) -> Response {
    match handoff_inner(&a, &headers, &bytes).await {
        Ok(v) => Json(v).into_response(),
        Err(f) => f.into_response(),
    }
}
async fn handoff_inner(a: &Authority, headers: &HeaderMap, bytes: &[u8]) -> Result<Value, Failure> {
    let principal = a.host_principal(headers).await?;
    let (scope, fence) = (principal.scope, principal.fence);
    if bytes.len() > 256 * 1024 {
        return Err(Failure::invalid());
    }
    let body: Value = serde_json::from_slice(bytes).map_err(|_| Failure::invalid())?;
    let repository = crate::memory::capture::capture_repository(&scope)
        .ok_or_else(|| Failure::new(StatusCode::NOT_IMPLEMENTED, "capture_unsupported"))?;
    let text = |k: &str, max: usize| -> Result<String, Failure> {
        let v = body[k].as_str().ok_or_else(Failure::invalid)?;
        if v.is_empty() || v.len() > max {
            return Err(Failure::invalid());
        }
        Ok(v.to_owned())
    };
    let agent = text("agent", 16)?;
    let session = text("session_id", 200)?;
    let client_key = text("key", 128)?;
    let phase = text("phase", 16)?;
    if !["claude", "codex", "muse", "agy"].contains(&agent.as_str())
        || !["checkpoint", "compact", "final"].contains(&phase.as_str())
    {
        return Err(Failure::invalid());
    }
    let summary = body["summary"].as_str().ok_or_else(Failure::invalid)?;
    let mut cut = summary.len().min(crate::memory::capture::SUMMARY_BYTES);
    while !summary.is_char_boundary(cut) {
        cut -= 1;
    }
    let summary = summary[..cut].to_owned();
    let b = scope.binding_id;
    let key = format!(
        "host:{}",
        hex::encode(&digest(&[b.as_bytes(), client_key.as_bytes()])[..24])
    );
    // A retried handoff converges on its first receipt.
    let prior: Option<Uuid> = sqlx::query_scalar("SELECT receipt_id FROM memory_capture_requests WHERE binding_id=$1 AND actor_id=$2 AND authority_epoch=$3 AND request_key=$4")
        .bind(b).bind(scope.actor_id).bind(scope.authority_epoch).bind(&key)
        .fetch_optional(&a.pool).await.map_err(|_| Failure::unavailable())?;
    if let Some(id) = prior {
        return Ok(json!({"id":id,"phase":phase,"replayed":true}));
    }
    // EX-65: the owner's policy for this session, as the agent names it.
    if super::controls::session_refuses(&a.pool, &scope, &session, true).await? {
        return Err(Failure::new(StatusCode::FORBIDDEN, "policy_denied"));
    }
    let session_key = format!("{agent}:{session}");
    let observation = derived(b, "observation", &session_key);
    let source = Capture::new(a.store.clone())
        .register_binding_wide(
            &scope,
            &fence,
            AttestedSource {
                session_id: derived(b, "session", &session_key),
                observation: Observation {
                    id: observation,
                    repository_id: repository,
                    workspace_id: derived(b, "workspace", &session_key),
                    host_id: derived(b, "host", &principal.credential_id.to_string()),
                    commit_oid: None,
                    branch_ref: None,
                    dirty: false,
                    source_sequence: 0,
                },
                agent,
                client_version: VERSION,
                run_id: None,
                incarnation: derived(b, "incarnation", &session_key),
                lineage: derived(b, "lineage", &session_key),
                excluded: false,
                internal: false,
            },
        )
        .await
        .map_err(failure)?;
    let generation = Uuid::new_v4();
    let mut admitted = None;
    for end in [0, 1] {
        let reply = a
            .host_execute(
                &scope,
                &fence,
                "/capture/boundary",
                json!({"version":VERSION,"source_id":source,"observation_id":observation,"generation":generation,"end":end,"uncertain":false}),
                None,
            )
            .await?;
        if reply.status != 200 {
            return Err(Failure::new(
                StatusCode::from_u16(reply.status).unwrap_or(StatusCode::FORBIDDEN),
                "policy_denied",
            ));
        }
        let boundary: Boundary =
            serde_json::from_value(reply.body).map_err(|_| Failure::upstream())?;
        admitted = boundary
            .admission_id
            .map(|id| (id, boundary.start, boundary.end));
    }
    let (admission, start, end) =
        admitted.ok_or_else(|| Failure::new(StatusCode::FORBIDDEN, "policy_denied"))?;
    let list = |k: &str| -> Vec<Value> {
        body[k]
            .as_array()
            .map(|v| {
                v.iter()
                    .filter(|s| s.as_str().is_some_and(|s| s.len() <= 600))
                    .take(40)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    };
    let native = json!({"version":VERSION,"admission_id":admission,"source_id":source,"generation":generation,"start":start,"end":end,"phase":phase,"summary":summary,"files_touched":list("files_touched"),"commands_run":list("commands_run"),"usage":body.get("usage").filter(|v| v.is_object()).cloned().unwrap_or(json!({})),"effort":body.get("effort").filter(|v| v.is_object()).cloned().unwrap_or(json!({}))});
    let reply = a
        .host_execute(
            &scope,
            &fence,
            "/api/v1/memory/working-set-handoff",
            native,
            Some(key),
        )
        .await?;
    if reply.status != 200 {
        return Err(Failure::new(
            StatusCode::from_u16(reply.status).unwrap_or(StatusCode::FORBIDDEN),
            "capture_refused",
        ));
    }
    let receipt: Receipt = serde_json::from_value(reply.body).map_err(|_| Failure::upstream())?;
    sqlx::query("UPDATE memory_host_credentials SET last_capture_at=clock_timestamp() WHERE id=$1")
        .bind(principal.credential_id)
        .execute(&a.pool)
        .await
        .map_err(|_| Failure::unavailable())?;
    Ok(json!({"id":receipt.id,"phase":receipt.phase,"replayed":receipt.replayed}))
}

// ---- Local memory files ---------------------------------------------------

/// EX-15: the local-sync operations (roots, paths, admission, apply) for a
/// host credential the owner authorized, through the same engine and guards
/// as the ADE's ingress credential. `POST roots` registers one Claude memory
/// directory of this home for the scope's binding; the service derives its
/// observation from the authenticated credential. Owner review (preview and
/// reviewed apply) stays with an owner client.
async fn local_sync(
    State(a): State<Authority>,
    OriginalUri(uri): OriginalUri,
    method: Method,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    match local_sync_inner(&a, &uri, &method, &headers, &bytes).await {
        Ok(v) => v,
        Err(f) => f.into_response(),
    }
}
async fn local_sync_inner(
    a: &Authority,
    uri: &axum::http::Uri,
    method: &Method,
    headers: &HeaderMap,
    bytes: &[u8],
) -> Result<Response, Failure> {
    let principal = a.host_local_principal(headers).await?;
    let (scope, fence) = (principal.scope, principal.fence);
    if bytes.len() > 256 * 1024 || uri.query().is_some() {
        return Err(Failure::invalid());
    }
    let body: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(bytes).map_err(|_| Failure::invalid())?
    };
    let path = uri
        .path()
        .strip_prefix("/api/memory/v1/host/local-sync/")
        .ok_or_else(Failure::invalid)?;
    let local = LocalSync::new(a.store.clone());
    let (status, body) = if *method == Method::POST && path == "roots" {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Register {
            directory: String,
            workspace_root: String,
            directory_file_id: String,
        }
        let r: Register = serde_json::from_value(body).map_err(|_| Failure::invalid())?;
        let repository = crate::memory::capture::capture_repository(&scope)
            .ok_or_else(|| Failure::new(StatusCode::NOT_IMPLEMENTED, "local_sync_unsupported"))?;
        let b = scope.binding_id;
        // One root per memory directory. Its observation changes when the
        // directory is replaced or names another workspace, which makes its
        // sources require review again.
        let observation = Observation {
            id: derived(
                b,
                "local-observation",
                &format!(
                    "{}\0{}\0{}",
                    r.directory, r.workspace_root, r.directory_file_id
                ),
            ),
            repository_id: repository,
            workspace_id: derived(b, "local-workspace", &r.directory),
            host_id: derived(b, "host", &principal.credential_id.to_string()),
            commit_oid: None,
            branch_ref: None,
            dirty: false,
            source_sequence: 0,
        };
        let root = local
            .register_host(
                &scope,
                &fence,
                HostRoot {
                    observation,
                    directory: r.directory,
                    workspace_root: r.workspace_root,
                    directory_file_id: r.directory_file_id,
                },
            )
            .await
            .map_err(failure)?;
        (200, root)
    } else {
        let reply = local
            .dispatch(Dispatch {
                contract_version: ADAPTER_VERSION.into(),
                request_id: Uuid::new_v4(),
                scope: scope.clone(),
                fence: fence.clone(),
                method: method.to_string(),
                path: format!("/api/memory/v1/local-sync/{path}"),
                query: None,
                body,
                idempotency_key: headers
                    .get("idempotency-key")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned),
                expected_revision: None,
                stream_cursor: None,
            })
            .await;
        (reply.status, reply.body)
    };
    a.recheck(&scope, &fence).await?;
    Ok((
        StatusCode::from_u16(status).map_err(|_| Failure::upstream())?,
        Json(body),
    )
        .into_response())
}

// ---- Client bundle --------------------------------------------------------

/// What a host installer verifies before writing or running anything: the
/// canonical digest, the exact file allowlist with per-file digests and sizes,
/// and the total size bound.
fn host_manifest() -> Value {
    let bundle = crate::agent_bundle::bundle();
    let files: Vec<Value> = bundle
        .files
        .iter()
        .map(|(path, text)| {
            json!({"path":path,"sha256":hex::encode(Sha256::digest(text.as_bytes())),"bytes":text.len()})
        })
        .collect();
    json!({"contract_version":bundle.manifest.contract_version,"client_protocol_version":bundle.manifest.client_protocol_version,"sha256":bundle.manifest.sha256,"canonical_bytes":bundle.manifest.canonical_bytes,"file_count":bundle.manifest.file_count,"max_bytes":MAX_BUNDLE_BYTES,"files":files})
}
async fn manifest(State(a): State<Authority>, headers: HeaderMap) -> Result<Json<Value>, Failure> {
    a.bundle_reader(&headers).await?;
    Ok(Json(host_manifest()))
}
async fn bundle(
    State(a): State<Authority>,
    headers: HeaderMap,
    Path(digest): Path<String>,
) -> Result<Json<Value>, Failure> {
    a.bundle_reader(&headers).await?;
    let bundle = crate::agent_bundle::bundle();
    if digest != bundle.manifest.sha256 {
        return Err(Failure::new(StatusCode::NOT_FOUND, "bundle_not_found"));
    }
    Ok(Json(
        json!({"manifest":host_manifest(),"files":bundle.files}),
    ))
}

// ---- First install (EX-39) -------------------------------------------------

/// The installer itself, for the copyable step the first-run guide shows:
/// `curl .../install.py | python3 - --url ... --code ...`. It is the same file
/// the bundle carries, public source with no secret in it.
async fn install_script(State(a): State<Authority>) -> Result<Response, Failure> {
    if !a.context.is_serving() {
        return Err(Failure::denied());
    }
    let text = crate::agent_bundle::files()
        .get("host_install.py")
        .copied()
        .ok_or_else(Failure::unavailable)?;
    Ok((
        [
            (header::CONTENT_TYPE, "text/x-python; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        text,
    )
        .into_response())
}

/// The one-time code from the guide, exchanged for this computer's host
/// credential. The code is the only thing ever shown in a browser.
async fn install_code(State(a): State<Authority>, bytes: Bytes) -> Result<Response, Failure> {
    if !a.context.is_serving() {
        return Err(Failure::denied());
    }
    if bytes.len() > 1024 {
        return Err(Failure::invalid());
    }
    let body: Value = serde_json::from_slice(&bytes).map_err(|_| Failure::invalid())?;
    let code = body["code"].as_str().ok_or_else(Failure::invalid)?;
    let credential = super::settings::redeem_install_code(&a.pool, code).await?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(credential)).into_response())
}

impl Authority {
    /// The bundle is read with a host credential, also by a computer that
    /// still waits for its owner's approval: installing is not acting.
    async fn bundle_reader(&self, headers: &HeaderMap) -> Result<(), Failure> {
        match self.host_principal(headers).await {
            Err(f) if f.code == "approval_required" => Ok(()),
            other => other.map(|_| ()),
        }
    }
}

/// Whether the owner approved this computer yet; the installer asks while it
/// waits. Answers only for a valid credential.
async fn approval(State(a): State<Authority>, headers: HeaderMap) -> Result<Response, Failure> {
    if !a.context.is_serving() {
        return Err(Failure::denied());
    }
    let hash = crate::auth::hash_secret(bearer(&headers)?);
    let approved: Option<bool> = sqlx::query_scalar("SELECT approved_at IS NOT NULL FROM memory_host_credentials WHERE token_hash=$1 AND revoked_at IS NULL AND expires_at>clock_timestamp()")
        .bind(hash)
        .fetch_optional(&a.pool)
        .await
        .map_err(|_| Failure::unavailable())?;
    let approved = approved.ok_or_else(Failure::denied)?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"approved": approved})),
    )
        .into_response())
}

/// How the install went, sent by the installer with the credential it got.
/// The answer says whether the computer may act yet.
async fn install_report(
    State(a): State<Authority>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, Failure> {
    if !a.context.is_serving() {
        return Err(Failure::denied());
    }
    if bytes.len() > 8 * 1024 {
        return Err(Failure::invalid());
    }
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .filter(|token| token.starts_with("memhost_"))
        .ok_or_else(Failure::denied)?;
    let report: Value = serde_json::from_slice(&bytes).map_err(|_| Failure::invalid())?;
    let approved = super::settings::record_install_report(&a.pool, token, &report).await?;
    Ok(Json(json!({"approved": approved})))
}
