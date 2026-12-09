//! EX-38: the memory screens' API for whoever is signed in on this listener.
//!
//! These are the routes the ADE's Memory window called on the ADE
//! (`/api/memory/v1`, `ade.memory.facade.v1`), answered here directly. The
//! browser names a project with `X-Memory-Binding` and nothing else: the
//! listener picks an owner grant of the signed-in account on that project,
//! loads its current Scope and Fence with every check a bearer request gets,
//! and runs the request through the same catalog, authorization and dispatch
//! as the agent listener. A route this service does not answer is refused as
//! `coverage_incomplete` and is missing from the capability answer, so a
//! screen says "not offered" instead of failing.
use super::{refusal, site_path, unavailable, Settings, Signed};
use crate::memory::service::{catalog, error::Failure};
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, OriginalUri, State},
    http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get},
    Json, Router,
};
use memory_protocol::{
    memory::{Dispatch, Fence, Scope, ADAPTER_VERSION, FACADE_VERSION},
    Uuid,
};
use serde_json::{json, Value};

const ROOT: &str = "/api/memory/v1";
/// As on the agent listener: a memory edit carries its whole text.
const BODY_LIMIT: usize = 256 * 1024;

pub(super) fn routes() -> Router<Settings> {
    Router::new()
        .route("/api/memory/v1/bindings", get(bindings))
        .route("/api/memory/v1/{*path}", any(dispatch))
        .route("/embed/api/memory/v1/bindings", get(bindings))
        .route("/embed/api/memory/v1/{*path}", any(dispatch))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
}

impl Settings {
    /// The owner grants this sign-in may use, one per project: the account's
    /// own, and for an embedded session only those of the ADE's actor. A
    /// writable grant is preferred to a read-only one.
    async fn memory_grants(
        &self,
        signed: &Signed,
        binding: Option<Uuid>,
    ) -> Result<Vec<Uuid>, Response> {
        sqlx::query_scalar(
            "SELECT id FROM (SELECT DISTINCT ON (b.id) g.id,b.scope_type,b.upstream_project_id \
             FROM memory_facade_grants g JOIN memory_facade_bindings b ON b.id=g.binding_id \
             WHERE b.account_id=$1 AND b.revoked_at IS NULL AND g.actor_kind='owner' \
             AND g.revoked_at IS NULL AND g.expires_at>clock_timestamp() \
             AND ($2::uuid IS NULL OR g.actor_id=$2) AND ($3::uuid IS NULL OR b.id=$3) \
             ORDER BY b.id,g.read_only,g.expires_at DESC,g.id) chosen \
             ORDER BY scope_type='global_user' DESC,upstream_project_id,id",
        )
        .bind(signed.account_id)
        .bind(signed.actor)
        .bind(binding)
        .fetch_all(&self.pool)
        .await
        .map_err(|_| unavailable())
    }

    /// Current Scope and Fence for the project the browser named.
    async fn memory_principal(
        &self,
        signed: &Signed,
        headers: &HeaderMap,
    ) -> Result<(Scope, Fence), Response> {
        let binding = headers
            .get("x-memory-binding")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| Uuid::parse_str(value).ok())
            .ok_or_else(|| Failure::invalid().into_response())?;
        // Another account's project and an unknown one look the same.
        let grant = self
            .memory_grants(signed, Some(binding))
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| refusal(StatusCode::NOT_FOUND, "not_found"))?;
        self.authority
            .grant_principal(grant)
            .await
            .map_err(IntoResponse::into_response)
    }
}

/// `GET bindings`: the projects of the signed-in account, its own memory first.
async fn bindings(
    State(site): State<Settings>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let signed = site.signed(&uri, &headers).await?;
    let mut items = Vec::new();
    for grant in site.memory_grants(&signed, None).await? {
        match site.authority.grant_principal(grant).await {
            Ok((scope, _)) => items.push(json!({"scope": scope, "expires_at": signed.expires_at})),
            // A project that is switched off or not ready is not listed.
            Err(failure) if failure.status == StatusCode::FORBIDDEN => {}
            Err(failure) => return Err(failure.into_response()),
        }
    }
    Ok(Json(json!({"contract_version": FACADE_VERSION, "items": items})).into_response())
}

async fn dispatch(
    State(site): State<Settings>,
    OriginalUri(uri): OriginalUri,
    method: Method,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, Response> {
    let signed = site.signed(&uri, &headers).await?;
    let invalid = || Failure::invalid().into_response();
    if headers
        .get("x-memory-contract")
        .is_some_and(|value| value != FACADE_VERSION)
    {
        return Err(invalid());
    }
    let path = site_path(&uri).strip_prefix(ROOT).ok_or_else(invalid)?;
    let (scope, fence) = site.memory_principal(&signed, &headers).await?;
    if path == "/controls/capabilities" && method == Method::GET {
        // EX-65: coverage comes from the inventory of connected computers.
        let mut body = site
            .authority
            .controls_capabilities(scope, fence)
            .await
            .map_err(IntoResponse::into_response)?;
        let expires_at = body["expires_at"]
            .as_i64()
            .ok_or_else(unavailable)?
            .min(signed.expires_at);
        body["contract_version"] = json!(FACADE_VERSION);
        body["expires_at"] = json!(expires_at);
        return Ok(Json(body).into_response());
    }
    let safe = matches!(method, Method::GET | Method::HEAD);
    if !safe {
        // What the page decided on must still be the policy in force.
        let seen = headers
            .get("x-memory-policy-epochs")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| serde_json::from_str::<Vec<i64>>(value).ok())
            .ok_or_else(invalid)?;
        if seen != fence.policy_epochs {
            return Err(Failure::changed().into_response());
        }
    }
    if crate::memory::service::data::is_download(&method, path) {
        return crate::memory::service::data::download(&site.authority, scope, fence, path)
            .await
            .map_err(IntoResponse::into_response);
    }
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).map_err(|_| invalid())?
    };
    // EX-65: the connect line names this listener's agent address.
    if path == "/hosts/connect" && method == Method::POST {
        return super::first_run::connect_line(&site, &signed, &scope, &fence, &body).await;
    }
    let source = catalog::registry()
        .iter()
        .filter(|route| route.method == method.as_str())
        .find_map(|route| route.actual_source(path))
        .ok_or_else(invalid)?;
    let text = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    let request_id = Uuid::new_v4();
    let reply = site
        .authority
        .execute(Dispatch {
            contract_version: ADAPTER_VERSION.into(),
            request_id,
            scope,
            fence,
            method: method.to_string(),
            path: source,
            query: uri.query().map(str::to_owned),
            body,
            idempotency_key: text("idempotency-key"),
            expected_revision: text("if-match"),
            stream_cursor: None,
        })
        .await
        .map_err(|mut failure| {
            failure.request_id = request_id;
            failure.into_response()
        })?;
    let status = StatusCode::from_u16(reply.status).map_err(|_| unavailable())?;
    let mut response = (status, Json(reply.body)).into_response();
    let out = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(&request_id.to_string()) {
        out.insert(HeaderName::from_static("x-memory-request-id"), value);
    }
    if let Some(value) = reply
        .receipt_id
        .and_then(|receipt| HeaderValue::from_str(&receipt.to_string()).ok())
    {
        out.insert(HeaderName::from_static("x-memory-receipt-id"), value);
    }
    if let Some(seconds) = reply.retry_after_seconds {
        out.insert(header::RETRY_AFTER, HeaderValue::from(seconds));
    }
    Ok(response)
}
