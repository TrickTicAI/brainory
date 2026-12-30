//! Standalone, explicitly provisioned authority. No ADE login or fleet broker.
#[cfg(test)]
mod ade_routes_tests;
mod backups;
mod bootstrap;
#[cfg(test)]
mod bootstrap_tests;
mod catalog;
#[cfg(test)]
mod causal_ab_tests;
mod compat;
#[cfg(test)]
mod compat_tests;
mod controls;
pub(in crate::memory) use controls::{
    location_ceiling, path_excluded, release_due, sensitive_promotion_allowed,
};
#[cfg(test)]
mod controls_tests;
mod data;
pub(in crate::memory) use data::safety_due;
#[cfg(test)]
mod data_safety_tests;
mod error;
mod features;
mod host;
#[cfg(test)]
mod host_local_sync_tests;
#[cfg(test)]
mod host_tests;
mod insight;
#[cfg(test)]
mod insight_tests;
#[cfg(test)]
mod installed_home_tests;
mod integration;
#[cfg(test)]
mod integration_tests;
mod items;
#[cfg(test)]
mod lifecycle_tests;
mod mcp;
#[cfg(test)]
mod memory_pages_tests;
#[cfg(test)]
mod principal_tests;
#[cfg(test)]
mod profile_tests;
#[cfg(test)]
mod project_defaults_tests;
#[cfg(test)]
mod restriction_tests;
mod restrictions;
mod scorecard;
mod synthetic_scope;
#[cfg(test)]
mod synthetic_scope_tests;
pub mod warmup;
#[cfg(test)]
mod write_rejection_tests;
#[cfg(test)]
mod write_replay_tests;
#[cfg(test)]
pub(in crate::memory) use scorecard::snapshot_due_at;
pub(in crate::memory) use scorecard::{alarms_due_at, snapshot_due};
mod chooser;
#[cfg(test)]
mod chooser_tests;
mod rules;
#[cfg(test)]
mod rules_tests;
#[cfg(test)]
mod scorecard_tests;
pub mod serving;
#[cfg(test)]
mod serving_tests;
pub mod settings;
pub mod settings_site;
#[cfg(test)]
mod settings_tests;
mod standing;
#[cfg(test)]
mod standing_tests;
#[cfg(test)]
mod tests;

use super::runtime_authority::RuntimeAuthority;
use super::store::items::{Error, ItemStore};
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, OriginalUri, State},
    http::{header, HeaderMap, Method, StatusCode},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, on, post, MethodFilter},
    Json, Router,
};
use error::Failure;
use memory_protocol::{memory::*, Uuid};
use serde_json::{json, Value};
use sqlx::{PgPool, Row};

/// Transport authentication evidence stays server-side, separate from the scope
/// it authorizes. Multiple service credentials can share one owner grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CredentialClass {
    Service,
    Agent,
}

#[derive(Clone, Debug)]
struct ResolvedPrincipal {
    credential_class: CredentialClass,
    credential_id: Uuid,
    grant_id: Uuid,
    scope: Scope,
    fence: Fence,
}

impl ResolvedPrincipal {
    fn same_credential(&self, other: &Self) -> bool {
        self.credential_class == other.credential_class
            && self.credential_id == other.credential_id
            && self.grant_id == other.grant_id
    }
}

#[derive(Clone)]
pub struct Authority {
    context: RuntimeAuthority,
    pool: PgPool,
    store: ItemStore,
    providers: Option<super::providers::registry::Providers>,
    /// EX-63: backup directory and custody; read from the environment when unset.
    safety: Option<std::sync::Arc<super::safety::Settings>>,
    /// EX-67: the reference worker, when the host configured checkouts.
    references: Option<super::reference::checkouts::Bound>,
}
/// Offered only while a reference worker is bound (EX-67).
const REFERENCE_REFRESH: &str = "POST /api/v1/memory/references/refresh";
impl Authority {
    /// Compatibility fixture root. Runtime entrypoints select context explicitly.
    pub fn new(pool: PgPool) -> Self {
        Self::with_context(RuntimeAuthority::owned_fixture(pool))
    }
    pub fn with_context(context: RuntimeAuthority) -> Self {
        Self {
            store: context.store(),
            pool: context.pool().clone(),
            context,
            providers: None,
            safety: None,
            references: None,
        }
    }
    /// Bind the reference worker over the host's configured checkouts, on this
    /// process's own runtime authority.
    pub fn with_references(
        mut self,
        checkouts: std::sync::Arc<super::reference::checkouts::Checkouts>,
    ) -> super::jobs::Result<Self> {
        self.references = Some(super::reference::checkouts::Bound::compose(
            self.context.clone(),
            checkouts,
        )?);
        Ok(self)
    }
    pub fn with_fixture_profile(mut self, path: &std::path::Path) -> super::jobs::Result<Self> {
        let (_, providers) =
            super::jobs::startup::configured_registry_with_context(self.context.clone(), path)?;
        self.providers = Some(providers);
        Ok(self)
    }
    /// A registry the process composed itself instead of loading a profile.
    /// Refused unless it was built on this same runtime authority.
    pub fn with_providers(
        mut self,
        providers: super::providers::registry::Providers,
    ) -> Option<Self> {
        if !self.context.same_context(providers.context()) {
            return None;
        }
        self.providers = Some(providers);
        Some(self)
    }
    pub fn router(self) -> Router {
        let mut router = Router::new()
            .route("/health", get(|| async { StatusCode::NO_CONTENT }))
            .route("/health/runtime", get(runtime_health))
            .route("/api/v1/memory/ade/negotiate", post(negotiate))
            .route("/api/v1/memory/ade/dispatch", post(dispatch))
            .route(
                "/api/v1/memory/ade/synthetic-scope",
                post(synthetic_scope::open),
            )
            .route(
                "/api/v1/memory/ade/integration",
                post(integration::dispatch),
            )
            .route(
                "/api/v1/memory/ade/restrictions",
                post(restrictions::dispatch),
            )
            // EX-38: a one-time sign-in ticket for the pages the ADE frames.
            .route(
                "/api/v1/memory/ade/embed-ticket",
                post(settings::embed_ticket),
            )
            .route(
                "/api/v1/memory/client-bundles/current",
                get(integration::manifest),
            )
            .route(
                "/api/v1/memory/client-bundles/{digest}",
                get(integration::bundle),
            )
            .route(
                "/api/v1/memory/scorecard/report",
                get(scorecard::owner_report),
            )
            .route(
                "/api/v1/memory/scorecard/daily-summary",
                get(scorecard::owner_report),
            )
            .route("/api/memory/v1/binding", get(binding));
        for route in catalog::registry() {
            router = router.route(
                &format!("/api/memory/v1{}", route.path),
                on(
                    MethodFilter::try_from(Method::from_bytes(route.method.as_bytes()).unwrap())
                        .unwrap(),
                    client_dispatch,
                ),
            );
        }
        // EX-07: the installed Metrix client's paths, only on a serving process.
        if self.context.is_serving() {
            router = compat::routes(router);
            // EX-10: native host capture and client bundle for host credentials.
            router = host::routes(router);
        }
        router
            .layer(DefaultBodyLimit::max(4 * 1024 * 1024))
            .layer(middleware::map_response(|mut response: Response| async {
                response
                    .headers_mut()
                    .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
                response
            }))
            .with_state(self)
    }

    async fn principal(
        &self,
        headers: &HeaderMap,
        adapter: bool,
    ) -> Result<ResolvedPrincipal, Failure> {
        let mut signin = host::SignIn::new(&self.pool);
        let principal = self.principal_on(&mut signin, headers, adapter).await?;
        host::step("principal").await;
        self.recheck_on(signin, &principal.scope, &principal.fence)
            .await?;
        Ok(principal)
    }

    // Resolve credentials and server-owned scope before the business enrollment
    // bootstrap. The private integration handler separately locks/access-checks
    // the base grant; normal routes always use principal() above.
    async fn principal_scope(
        &self,
        headers: &HeaderMap,
        adapter: bool,
    ) -> Result<ResolvedPrincipal, Failure> {
        self.principal_on(&mut host::SignIn::new(&self.pool), headers, adapter)
            .await
    }
    async fn principal_on(
        &self,
        signin: &mut host::SignIn,
        headers: &HeaderMap,
        adapter: bool,
    ) -> Result<ResolvedPrincipal, Failure> {
        if !self.context.enabled() && !self.context.is_closed_preparation() {
            return Err(Failure::unavailable());
        }
        // An ADE service credential maps to an explicit owner grant; an agent
        // bearer maps only to its own agent grant. Neither accepts owner login.
        let hash = crate::auth::hash_secret(bearer(headers)?);
        let identity: Option<(Uuid, Uuid)> = if adapter {
            sqlx::query_as("SELECT c.id,c.grant_id FROM memory_service_credentials c JOIN memory_facade_grants g ON g.id=c.grant_id WHERE c.token_hash=$1 AND c.revoked_at IS NULL AND c.expires_at>clock_timestamp() AND security_authority_current(c.security_generation) AND g.actor_kind='owner'")
                .bind(hash).fetch_optional(signin.connection().await?).await.map_err(|_| Failure::unavailable())?
        } else if headers.contains_key(host::SCOPE_HEADER) {
            // EX-10: a host credential names its scope; never an agent bearer.
            self.host_grant_on(signin, &hash, headers).await?
        } else {
            sqlx::query_as(
                "SELECT credential_id,id FROM memory_facade_grants WHERE token_hash=$1 AND actor_kind='agent'",
            )
            .bind(hash)
            .fetch_optional(signin.connection().await?)
            .await
            .map_err(|_| Failure::unavailable())?
        };
        let (credential_id, grant) = identity.ok_or_else(Failure::denied)?;
        let (scope, fence) = self.grant_principal_on(signin, grant).await?;
        if let Some(binding) = headers.get("x-memory-binding") {
            if binding.to_str().ok().and_then(|v| v.parse::<Uuid>().ok()) != Some(scope.binding_id)
            {
                return Err(Failure::denied());
            }
        }
        Ok(ResolvedPrincipal {
            credential_class: if adapter {
                CredentialClass::Service
            } else {
                CredentialClass::Agent
            },
            credential_id,
            grant_id: grant,
            scope,
            fence,
        })
    }
    /// Current Scope and Fence of one grant, loaded from SQL with every grant,
    /// binding, account, authority and store-state check. Shared by every
    /// credential class; none of them supplies its own scope.
    async fn grant_principal(&self, grant: Uuid) -> Result<(Scope, Fence), Failure> {
        self.grant_principal_on(&mut host::SignIn::new(&self.pool), grant)
            .await
    }
    async fn grant_principal_on(
        &self,
        signin: &mut host::SignIn,
        grant: Uuid,
    ) -> Result<(Scope, Fence), Failure> {
        let row = sqlx::query("SELECT a.id AS tenant_id,g.actor_id,v.installation_id,v.id AS authority_id,v.epoch,b.id AS binding_id,b.revision AS binding_revision,b.repository_id,b.scope_type,a.upstream_owner_id,b.upstream_project_id,g.actor_kind,g.revision AS grant_revision,g.capabilities,g.sensitivities,g.read_only,s.policy_epochs,s.permission_revision,s.deletion_watermark,s.mode,s.paused FROM memory_facade_grants g JOIN memory_facade_bindings b ON b.id=g.binding_id JOIN memory_facade_accounts a ON a.id=b.account_id JOIN memory_facade_authorities v ON v.id=a.authority_id JOIN memory_item_store_state s ON s.binding_id=b.id WHERE g.id=$1 AND g.revoked_at IS NULL AND g.expires_at>clock_timestamp() AND security_authority_current(g.security_generation) AND b.revoked_at IS NULL AND a.revoked_at IS NULL AND v.revoked_at IS NULL AND s.fixture_only=$2 AND ((($2 OR $3) AND s.restore_ready) OR (NOT $2 AND NOT $3 AND NOT s.restore_ready AND s.mode='off' AND s.paused))")
            .bind(grant).bind(self.context.fixture()).bind(self.context.enabled() && !self.context.fixture()).fetch_optional(signin.connection().await?).await.map_err(|_| Failure::unavailable())?.ok_or_else(Failure::denied)?;
        let decode = || -> Result<(Scope, Fence), sqlx::Error> {
            Ok((
                Scope {
                    tenant_id: row.try_get("tenant_id")?,
                    actor_id: row.try_get("actor_id")?,
                    installation_id: row.try_get("installation_id")?,
                    authority_id: row.try_get("authority_id")?,
                    authority_epoch: row.try_get("epoch")?,
                    binding_id: row.try_get("binding_id")?,
                    binding_revision: row.try_get("binding_revision")?,
                    repository_id: row.try_get("repository_id")?,
                    scope_type: row.try_get("scope_type")?,
                    upstream_owner_id: row.try_get("upstream_owner_id")?,
                    upstream_project_id: row.try_get("upstream_project_id")?,
                    actor_kind: if row.try_get::<String, _>("actor_kind")? == "owner" {
                        ActorKind::Owner
                    } else {
                        ActorKind::Agent
                    },
                    grant_revision: row.try_get("grant_revision")?,
                    capabilities: row.try_get("capabilities")?,
                    sensitivities: row.try_get("sensitivities")?,
                    read_only: row.try_get("read_only")?,
                },
                Fence {
                    policy_epochs: row.try_get("policy_epochs")?,
                    permission_revision: row.try_get("permission_revision")?,
                    deletion_watermark: row.try_get("deletion_watermark")?,
                    paused: row.try_get("paused")?,
                    mode: match row.try_get::<String, _>("mode")?.as_str() {
                        "learn" => Mode::Learn,
                        "off" => Mode::Off,
                        _ => Mode::ReadOnly,
                    },
                },
            ))
        };
        decode().map_err(|_| Failure::unavailable())
    }
    async fn recheck(&self, scope: &Scope, fence: &Fence) -> Result<(), Failure> {
        let cap = scope.capabilities.first().ok_or_else(Failure::denied)?;
        self.store
            .access(scope, fence, cap, false)
            .await
            .map_err(failure)?
            .commit()
            .await
            .map_err(failure)
    }
    /// `recheck` on the connection of the sign-in it completes.
    async fn recheck_on(
        &self,
        signin: host::SignIn,
        scope: &Scope,
        fence: &Fence,
    ) -> Result<(), Failure> {
        let cap = scope.capabilities.first().ok_or_else(Failure::denied)?;
        let tx = signin.begin().await.map_err(|e| failure(e.into()))?;
        self.store
            .access_in(tx, scope, fence, cap, false)
            .await
            .map_err(failure)?
            .commit()
            .await
            .map_err(failure)
    }
    async fn capabilities(
        &self,
        scope: Scope,
        fence: Fence,
    ) -> Result<AuthorityCapabilities, Failure> {
        self.recheck(&scope, &fence).await?;
        let mut caps = Self::capability_metadata(scope, fence, false);
        if self.references.is_none() {
            caps.operations.retain(|op| op != REFERENCE_REFRESH);
        }
        Ok(caps)
    }
    fn capability_metadata(scope: Scope, fence: Fence, closed: bool) -> AuthorityCapabilities {
        AuthorityCapabilities {
            contract_version: ADAPTER_VERSION.into(),
            business_context_version: Some(BUSINESS_CONTEXT_VERSION.into()),
            scope: scope.clone(),
            fence: fence.clone(),
            operations: catalog::registry()
                .iter()
                .filter(|r| catalog::discoverable(r, &scope, &fence))
                .filter(|r| closed || !catalog::withdrawn(r))
                .filter(|r| !closed || (!scope.read_only && bootstrap::setup_route(&r.source)))
                .map(|r| r.operation())
                .collect(),
            expires_at: time::OffsetDateTime::now_utc().unix_timestamp() + 30,
            atomic_idempotency: true,
            commit_fencing: true,
            scoped_resources: true,
            // Preserve the source's incomplete activation gate: no inventory or
            // restore coverage is invented by moving the engine into a service.
            controls_version: None,
            inventory_complete: false,
            required_components: vec![],
            coverage: vec![],
        }
    }
    /// The adapter and client facade: item routes answer in the facade shapes.
    async fn execute(&self, request: Dispatch) -> Result<DispatchReply, Failure> {
        Box::pin(self.execute_as(request, false)).await
    }
    /// The Metrix front door reads the native item shapes and maps them itself.
    async fn execute_native(&self, request: Dispatch) -> Result<DispatchReply, Failure> {
        Box::pin(self.execute_as(request, true)).await
    }
    async fn execute_as(&self, request: Dispatch, native: bool) -> Result<DispatchReply, Failure> {
        if request.contract_version != ADAPTER_VERSION {
            return Err(Failure::invalid());
        }
        let route = catalog::registry()
            .iter()
            .find(|r| {
                if r.method != request.method {
                    return false;
                }
                let mut source_route = (*r).clone();
                source_route.path = r.source.clone();
                source_route.actual_source(&request.path).is_some()
            })
            .ok_or_else(Failure::invalid)?;
        if catalog::withdrawn(route)
            || (self.references.is_none() && route.operation() == REFERENCE_REFRESH)
        {
            return Err(Failure::unsupported());
        }
        catalog::authorize(route, &request.scope, &request.body, Some(&request.fence))?;
        if let Some(query) = &request.query {
            if query.len() > 8192 {
                return Err(Failure::invalid());
            }
            let url = reqwest::Url::parse(&format!("http://fixture.invalid/?{query}"))
                .map_err(|_| Failure::invalid())?;
            for (key, value) in url.query_pairs() {
                catalog::selectors(&request.scope, &json!({key.as_ref():value.as_ref()}))?;
            }
        }
        // Fixture processes keep mutations limited to owned EX-02 features.
        // A serving process admits every effect for operator-enabled real
        // bindings; each store operation still runs its own grant/Fence checks.
        let feedback_tool = request.path.ends_with("/mcp")
            && super::service::mcp::tool(&request.body) == Some("memory.mark_useful");
        if route.effect(&request.body)
            && !self.context.is_serving()
            && !features::handles(&request.path)
            && !insight::mutation(&request.path)
            && !feedback_tool
        {
            return Err(Failure::unsupported());
        }
        // EX-65: a policy change moves the fence it was admitted under, so
        // these check their own commit instead of the recheck below.
        if controls::handles(&request) {
            return Box::pin(controls::dispatch(self, request)).await;
        }
        let scope = request.scope.clone();
        let fence = request.fence.clone();
        let path = request.path.as_str();
        let receipt_only = data::content_free_receipt(&request.method, path);
        let mut reply = if path.starts_with("/api/v1/settings/")
            || path.starts_with("/api/memory/v1/settings/")
            || path == "/api/v1/secrets"
            || path.starts_with("/api/v1/secrets/")
        {
            self.providers
                .as_ref()
                .ok_or_else(Failure::unsupported)?
                .dispatch(request)
                .await
        } else if path.starts_with("/api/v1/operations/backups") {
            Box::pin(backups::dispatch(self, request)).await?
        } else if path.starts_with("/api/memory/v1/data/") {
            Box::pin(data::dispatch(self, request)).await?
        } else if path.starts_with("/api/v1/memory/embeddings/")
            || path.starts_with("/api/memory/v1/embeddings/")
        {
            let providers = self.providers.as_ref().ok_or_else(Failure::unsupported)?;
            super::jobs::reindex::Reindex::with_context(self.context.clone(), providers.clone())
                .map_err(|_| Failure::unavailable())?
                .dispatch(request)
                .await
        } else if path.starts_with("/api/memory/v1/rerank/") {
            let providers = self.providers.as_ref().ok_or_else(Failure::unsupported)?;
            super::providers::rerank::Rerank::with_context(self.context.clone(), providers.clone())
                .map_err(|_| Failure::unavailable())?
                .dispatch(request)
                .await
        } else if path.starts_with("/api/v1/memory/candidates")
            || path.starts_with("/api/v1/memory/review-requests")
        {
            self.store.dispatch_writes(request).await.map_err(failure)?
        } else if !native && items::scope_route(&request) {
            Box::pin(items::scope(self, request)).await?
        } else if !native && items::handles(&request) {
            Box::pin(items::dispatch(self, request)).await?
        } else if path == "/api/v1/memory/health" || path == "/api/v1/memory/stats" {
            Box::pin(health(self, request)).await?
        } else if insight::handles(path) {
            Box::pin(insight::dispatch(self, request)).await?
        } else if path.starts_with("/api/v1/memory/references/")
            || path.starts_with("/api/memory/v1/references/")
        {
            let refs = super::reference::References::from_store(self.store.clone());
            match &self.references {
                Some(bound) => refs.dispatch_bound(request, bound).await,
                None => refs.dispatch(request).await,
            }
            .map_err(failure)?
        } else if features::handles(path) {
            features::dispatch(self, request).await?
        } else if path.contains("/context/") || path.ends_with("/context-pack") {
            let mut context = super::context::Context::new(self.store.clone());
            if request.body.get("recall_composition").is_some() {
                context.retrieval.provider = self
                    .providers
                    .as_ref()
                    .map(|providers| {
                        let rerank = super::providers::rerank::Rerank::with_context(
                            self.context.clone(),
                            providers.clone(),
                        )
                        .map_err(|_| Failure::unavailable())?;
                        Ok::<_, Failure>(std::sync::Arc::new(
                            super::providers::rerank::retrieval::RetrievalProvider::scoped(rerank),
                        )
                            as std::sync::Arc<dyn super::retrieval::provider::Provider>)
                    })
                    .transpose()?;
            }
            if std::env::var("TRICKTIC_MEMORY_BOUNDED_RECALL").as_deref() == Ok("1") {
                context.bounded = self
                    .providers
                    .clone()
                    .map(super::context::bounded::Worker::configured);
            }
            context.dispatch(request).await.map_err(failure)?
        } else if path.contains("/local-sync/") {
            super::local_sync::LocalSync::new(self.store.clone())
                .dispatch(request)
                .await
        } else if path.contains("/documents/") {
            super::documents::Documents::new(self.store.clone())
                .dispatch(request)
                .await
        } else if path.contains("/capture/")
            || path == "/api/v1/memory/working-set-handoff"
            || (path.starts_with("/api/v1/runs/") && path.ends_with("/memory/working-set-handoff"))
        {
            super::capture::Capture::new(self.store.clone())
                .dispatch(request)
                .await
        } else if path.contains("/clients/") || path.contains("/hosts/") {
            super::clients::Fleet::new(self.store.clone())
                .dispatch(request)
                .await
        } else if path.contains("/mcp")
            || path.contains("/memories")
            || path.ends_with("/recall-preview")
            || path.ends_with("/recall-events")
        {
            super::retrieval::Retrieval {
                store: self.store.clone(),
                provider: self
                    .providers
                    .as_ref()
                    .map(|providers| {
                        let rerank = super::providers::rerank::Rerank::with_context(
                            self.context.clone(),
                            providers.clone(),
                        )
                        .map_err(|_| Failure::unavailable())?;
                        Ok::<_, Failure>(std::sync::Arc::new(
                            super::providers::rerank::retrieval::RetrievalProvider::scoped(rerank),
                        )
                            as std::sync::Arc<dyn super::retrieval::provider::Provider>)
                    })
                    .transpose()?,
            }
            .dispatch_retrieval(request)
            .await
            .map_err(failure)?
        } else {
            self.store.dispatch(request).await.map_err(failure)?
        };
        if receipt_only {
            reply.fence = data::receipt_fence(self, &scope, &fence).await?;
        } else {
            self.recheck(&scope, &fence).await?;
        }
        Ok(reply)
    }
}

/// EX-13: the binding's memory health (with `include_diagnostics`) and stats.
async fn health(a: &Authority, r: Dispatch) -> Result<DispatchReply, Failure> {
    let mut include_diagnostics = None;
    if let Some(query) = r.query.as_deref().filter(|q| !q.is_empty()) {
        let url = reqwest::Url::parse(&format!("http://fixture.invalid/?{query}"))
            .map_err(|_| Failure::invalid())?;
        for (key, value) in url.query_pairs() {
            include_diagnostics = match (key.as_ref(), value.as_ref(), include_diagnostics) {
                ("include_diagnostics", "true", None) if r.path.ends_with("/health") => Some(true),
                ("include_diagnostics", "false", None) if r.path.ends_with("/health") => {
                    Some(false)
                }
                _ => return Err(Failure::invalid()),
            };
        }
    }
    let health = super::health::Health::new(a.store.clone());
    let body = if r.path.ends_with("/health") {
        health
            .health(&r.scope, &r.fence, include_diagnostics.unwrap_or(false))
            .await
    } else {
        health.stats(&r.scope, &r.fence).await
    }
    .map_err(failure)?;
    Ok(DispatchReply {
        contract_version: ADAPTER_VERSION.into(),
        request_id: r.request_id,
        scope: r.scope,
        fence: r.fence,
        status: 200,
        body,
        retry_after_seconds: None,
        receipt_id: None,
        download: None,
    })
}
/// Bounded database/worker liveness, without content or authority disclosure.
/// Production controls, model availability and family coverage are separate.
async fn runtime_health(State(a): State<Authority>) -> StatusCode {
    let check = sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM memory_runtime_heartbeats WHERE component='worker' AND last_seen BETWEEN clock_timestamp()-interval '45 seconds' AND clock_timestamp()+interval '1 second') AND NOT EXISTS(SELECT 1 FROM memory_waiting_saves WHERE created_at<clock_timestamp()-make_interval(secs=>$1::double precision))")
        .bind(crate::memory::health::judging::SAVE_SLO_SECONDS as f64)
        .fetch_one(&a.pool);
    match tokio::time::timeout(std::time::Duration::from_secs(2), check).await {
        Ok(Ok(true)) => StatusCode::NO_CONTENT,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}
fn bearer(headers: &HeaderMap) -> Result<&str, Failure> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|v| !v.is_empty() && v.len() <= 4096)
        .ok_or_else(Failure::denied)
}
fn failure(error: Error) -> Failure {
    match error {
        Error::Denied => Failure::denied(),
        Error::Invalid => Failure::invalid(),
        Error::SecretProhibited => Failure::new(StatusCode::BAD_REQUEST, "secret_prohibited"),
        Error::Conflict | Error::Expired => Failure::changed(),
        Error::NotFound => Failure::new(StatusCode::NOT_FOUND, "not_found"),
        Error::Timeout => Failure::new(StatusCode::GATEWAY_TIMEOUT, "request_timeout"),
        Error::ProviderTimeout => Failure::new(StatusCode::GATEWAY_TIMEOUT, "provider_timeout"),
        Error::ProviderUnavailable => {
            Failure::new(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable")
        }
        Error::RateLimited => Failure::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited"),
        Error::Internal | Error::Incomplete => {
            Failure::new(StatusCode::INTERNAL_SERVER_ERROR, "internal")
        }
        _ => Failure::unavailable(),
    }
}
async fn negotiate(
    State(a): State<Authority>,
    headers: HeaderMap,
    Json(r): Json<Negotiation>,
) -> Result<Json<AuthorityCapabilities>, Failure> {
    if a.context.is_closed_preparation() {
        return bootstrap::negotiate(&a, &headers, r).await.map(Json);
    }
    let principal = a.principal(&headers, true).await?;
    if r.contract_version != ADAPTER_VERSION || r.scope != principal.scope {
        return Err(Failure::denied());
    }
    Ok(Json(
        a.capabilities(principal.scope, principal.fence).await?,
    ))
}
async fn dispatch(
    State(a): State<Authority>,
    headers: HeaderMap,
    Json(r): Json<Dispatch>,
) -> Result<Json<DispatchReply>, Failure> {
    if a.context.is_closed_preparation() {
        return bootstrap::dispatch(&a, &headers, r).await.map(Json);
    }
    let principal = a.principal(&headers, true).await?;
    if r.scope != principal.scope {
        return Err(Failure::denied());
    }
    if r.fence != principal.fence {
        return Err(Failure::changed());
    }
    Ok(Json(a.execute(r).await?))
}
async fn binding(
    State(a): State<Authority>,
    headers: HeaderMap,
) -> Result<Json<BindingView>, Failure> {
    let principal = if a.context.is_closed_preparation() {
        bootstrap::agent_metadata(&a, &headers).await?
    } else {
        a.principal(&headers, false).await?
    };
    Ok(Json(BindingView {
        scope: principal.scope,
        expires_at: time::OffsetDateTime::now_utc().unix_timestamp() + 30,
    }))
}
async fn client_dispatch(
    state: State<Authority>,
    uri: OriginalUri,
    method: Method,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, Failure> {
    crate::memory::retrieval::timing::http_capture(client_dispatch_inner(
        state, uri, method, headers, bytes,
    ))
    .await
}
async fn client_dispatch_inner(
    State(a): State<Authority>,
    OriginalUri(uri): OriginalUri,
    method: Method,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, Failure> {
    if a.context.is_closed_preparation() {
        if method != Method::GET
            || uri.path() != "/api/memory/v1/controls/capabilities"
            || uri.query().is_some()
            || !bytes.is_empty()
        {
            return Err(Failure::unsupported());
        }
        if headers
            .get("x-memory-contract")
            .is_some_and(|v| v != FACADE_VERSION)
        {
            return Err(Failure::invalid());
        }
        let p = bootstrap::agent_metadata(&a, &headers).await?;
        return Ok(Json(Authority::capability_metadata(p.scope, p.fence, true)).into_response());
    }
    let started = tokio::time::Instant::now();
    let principal = a.principal(&headers, false).await?;
    let admission = started.elapsed();
    let scope = principal.scope;
    let fence = principal.fence;
    if headers
        .get("x-memory-contract")
        .is_some_and(|v| v != FACADE_VERSION)
    {
        return Err(Failure::invalid());
    }
    let path = uri
        .path()
        .strip_prefix("/api/memory/v1")
        .ok_or_else(Failure::invalid)?;
    if bytes.len() > 256 * 1024 && path != "/documents/ingest" {
        return Err(Failure::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload_too_large",
        ));
    }
    if path == "/controls/capabilities" {
        return Ok(Json(a.controls_capabilities(scope, fence).await?).into_response());
    }
    let mut body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).map_err(|_| Failure::invalid())?
    };
    // EX-65: the owner's policy for the agent session that sent this.
    if let Some(session) = headers
        .get("x-memory-session-id")
        .filter(|_| headers.contains_key(host::SCOPE_HEADER))
        .and_then(|v| v.to_str().ok())
    {
        let learning = matches!(path, "/mcp" | "/mcp/read-only")
            && mcp::tool(&body).is_some_and(|t| !matches!(t, "recall" | "memory.promotion_status"));
        if controls::session_refuses(&a.pool, &scope, session, learning).await? {
            return Err(Failure::new(StatusCode::FORBIDDEN, "policy_denied"));
        }
    }
    // Negotiate only on the ordinary host pair. Old servers ignore the
    // header and their clients continue attaching the project leg first.
    if path == "/recall-events"
        && headers.contains_key(host::SCOPE_HEADER)
        && body["action"] == "begin"
        && body["expected_legs"] == 2
    {
        let (header, action) = if body["automatic"] == false {
            ("x-memory-parallel-asked", "begin_parallel_asked")
        } else {
            ("x-memory-parallel-automatic", "begin_parallel_automatic")
        };
        if headers.get(header).is_some_and(|v| v == "1") {
            host::apply_session(&headers, scope.binding_id, &mut body)?;
            body["action"] = json!(action);
        }
    }
    if headers.contains_key(host::SCOPE_HEADER) && matches!(path, "/mcp" | "/mcp/read-only") {
        host::recall_session(&headers, scope.binding_id, &mut body)?;
    }
    if headers.contains_key(host::SCOPE_HEADER)
        && matches!(
            path,
            "/context-pack" | "/quality/causal-ab/session" | "/quality/causal-ab/outcomes"
        )
    {
        host::apply_session(&headers, scope.binding_id, &mut body)?;
    }
    if data::is_download(&method, path) {
        return data::download(&a, scope, fence, path).await;
    }
    let (source, route) = catalog::registry()
        .iter()
        .filter(|r| r.method == method.as_str())
        .find_map(|r| r.actual_source(path).map(|s| (s, r.path.clone())))
        .ok_or_else(Failure::invalid)?;
    crate::memory::retrieval::timing::http_admitted();
    // EX-160: content-free route timing. The tool name comes from a fixed
    // catalog; recall's own stages are kept on its observation receipt.
    let tool = mcp::tool(&body)
        .filter(|t| mcp::TIMED_TOOLS.contains(t))
        .map(str::to_owned);
    let prepared = started.elapsed();
    let reply = a
        .execute(Dispatch {
            contract_version: ADAPTER_VERSION.into(),
            request_id: Uuid::new_v4(),
            scope,
            fence,
            method: method.to_string(),
            path: source,
            query: uri.query().map(str::to_owned),
            body,
            idempotency_key: headers
                .get("idempotency-key")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned),
            expected_revision: headers
                .get(header::IF_MATCH)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned),
            stream_cursor: None,
        })
        .await;
    let total = started.elapsed();
    let ms = |d: std::time::Duration| d.as_micros() as f64 / 1000.0;
    let status = reply.as_ref().map(|r| r.status).unwrap_or(0);
    if crate::memory::candidates::timing::log_request(ms(total)) {
        crate::memory::candidates::timing::log(json!({"route":route,"tool":tool,"status":status,
            "admission_ms":ms(admission),"prepare_ms":ms(prepared - admission),
            "execute_ms":ms(total - prepared),"total_ms":ms(total)}));
    }
    let reply = reply?;
    let mut response = (
        StatusCode::from_u16(reply.status).map_err(|_| Failure::upstream())?,
        Json(reply.body),
    )
        .into_response();
    let timing = format!(
        "admission;dur={:.1}, prepare;dur={:.1}, execute;dur={:.1}, total;dur={:.1}",
        ms(admission),
        ms(prepared - admission),
        ms(total - prepared),
        ms(total)
    );
    if let Ok(value) = header::HeaderValue::from_str(&timing) {
        response.headers_mut().insert("server-timing", value);
    }
    Ok(response)
}

#[cfg(test)]
mod benchmark_tests;
