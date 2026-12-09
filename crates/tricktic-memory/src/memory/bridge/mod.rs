//! Explicit allowlisted transport to the one configured memory authority.
mod catalog;
mod credentials;
mod dispatch;
mod download;
mod error;
mod identity;
mod mcp;
pub(crate) mod specialist;
mod store;
#[cfg(test)]
mod tests;
mod transport;

use crate::AppState;
use axum::{
    body::Bytes,
    extract::{ConnectInfo, DefaultBodyLimit, OriginalUri, State},
    http::{header, HeaderMap, Method, StatusCode},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, on, MethodFilter},
    Json, Router,
};
use error::Failure;
use memory_protocol::{memory::*, Uuid};
use serde_json::{json, Value};
use std::{net::SocketAddr, path::PathBuf, time::Duration};

#[derive(Clone)]
struct Bridge {
    app: AppState,
    credentials: PathBuf,
    timeout: Duration,
}
pub fn routes(app: AppState) -> Router {
    router(Bridge {
        app,
        credentials: PathBuf::from("/var/lib/remote-session/memory-credentials"),
        timeout: Duration::from_secs(15),
    })
}
fn router(state: Bridge) -> Router {
    let mut router = Router::new().route("/api/memory/v1/bindings", get(bindings));
    router = router.route("/api/memory/v1/binding", get(binding).delete(revoke));
    for r in catalog::registry() {
        let method = Method::from_bytes(r.method.as_bytes()).expect("registry method");
        router = router.route(
            &format!("/api/memory/v1{}", r.path),
            on(
                MethodFilter::try_from(method).expect("method filter"),
                forward,
            ),
        );
    }
    router
        .layer(DefaultBodyLimit::max(4 * 1024 * 1024))
        .layer(middleware::map_response(no_store))
        .with_state(state)
}
async fn no_store(mut r: Response) -> Response {
    r.headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    r.headers_mut()
        .insert("x-memory-contract", FACADE_VERSION.parse().unwrap());
    r
}
fn binding_id(headers: &HeaderMap) -> Result<Uuid, Failure> {
    headers
        .get("x-memory-binding")
        .and_then(|h| h.to_str().ok())
        .and_then(|v| Uuid::parse_str(v).ok())
        .ok_or_else(Failure::invalid)
}
async fn bindings(
    State(s): State<Bridge>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<Value>, Failure> {
    let p = identity::authenticate(&s.app, &headers, peer).await?;
    let rows: Vec<_> = store::bindings(&s.app.db, &p)
        .await?
        .into_iter()
        .map(|b| b.view())
        .collect();
    Ok(Json(
        json!({"contract_version":FACADE_VERSION,"items":rows}),
    ))
}
async fn binding(
    State(s): State<Bridge>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<BindingView>, Failure> {
    let p = identity::authenticate(&s.app, &headers, peer).await?;
    Ok(Json(
        store::load(&s.app.db, &p, binding_id(&headers)?)
            .await?
            .view(),
    ))
}
async fn revoke(
    State(s): State<Bridge>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<StatusCode, Failure> {
    let p = identity::authenticate(&s.app, &headers, peer).await?;
    let b = store::load(&s.app.db, &p, binding_id(&headers)?).await?;
    let revision = headers
        .get(header::IF_MATCH)
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.strip_prefix('"'))
        .and_then(|s| s.strip_suffix('"'))
        .and_then(|s| s.parse().ok())
        .ok_or_else(Failure::invalid)?;
    let id = Uuid::new_v4();
    store::audit(&s.app.db, &b, id, "DELETE binding", "admitted").await?;
    store::revoke(&s.app.db, &p, &b, revision).await?;
    store::audit(&s.app.db, &b, id, "DELETE binding", "revoked").await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn forward(
    State(s): State<Bridge>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    OriginalUri(uri): OriginalUri,
    method: Method,
    headers: HeaderMap,
    bytes: Result<Bytes, axum::extract::rejection::BytesRejection>,
) -> Result<Response, Failure> {
    let bytes =
        bytes.map_err(|_| Failure::new(StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large"))?;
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
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).map_err(|_| Failure::invalid())?
    };
    let (route, source) = catalog::registry()
        .iter()
        .filter(|r| r.method == method.as_str())
        .find_map(|r| r.actual_source(path).map(|source| (r, source)))
        .ok_or_else(Failure::invalid)?;
    let p = identity::authenticate(&s.app, &headers, peer).await?;
    let b = store::load(&s.app.db, &p, binding_id(&headers)?).await?;
    let id = Uuid::new_v4();
    let operation = route.operation();
    let rpc_id = body.get("id").cloned().unwrap_or(Value::Null);
    let result = dispatch::run(
        &s,
        peer,
        &headers,
        route,
        &b,
        &source,
        uri.query(),
        body,
        id,
    )
    .await;
    let outcome = match &result {
        Ok(_) if route.path == "/data/downloads/{handle}" => "streaming",
        Ok(_) => "completed",
        Err(f) => f.code,
    };
    store::audit(&s.app.db, &b, id, &operation, outcome).await?;
    let result = result.map_err(|mut f| {
        f.request_id = id;
        f
    });
    if route.kind == "mcp" && route.method == "POST" {
        match result {
            Err(f) if f.code == "method_not_found" || f.code == "invalid_request" => {
                return Ok(mcp::failure(f, rpc_id))
            }
            other => return other,
        }
    }
    result
}
