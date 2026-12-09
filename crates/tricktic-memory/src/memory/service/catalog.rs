use super::error::Failure;
use memory_protocol::memory::{ActorKind, Fence, Mode, Scope};
use serde::Deserialize;
use serde_json::Value;
use std::sync::OnceLock;

#[derive(Clone, Debug, Deserialize)]
pub(super) struct Route {
    pub method: String,
    pub path: String,
    pub source: String,
    pub capability: String,
    pub kind: String,
}
/// EX-13: source routes this service does not answer yet, so negotiate does
/// not advertise them and dispatch refuses them as `coverage_incomplete` (the
/// ADE shows "not offered", not an outage). Each entry is (method, source path
/// prefix, reason); a prefix ending in '/' covers every route under it.
/// `docs/ops/ade-routes.md` lists the same routes for operators.
pub(super) const WITHDRAWN: &[(&str, &str, &str)] = &[
    ("POST", "/api/v1/memory/health/capture-outbox", "no store for client capture-outbox reports"),
    ("*", "/api/v1/memory/agent-tokens", "agent credentials are issued by operator enrollment, not over the ADE API"),
    ("*", "/api/v1/memory/agent-tokens/", "agent credentials are issued by operator enrollment, not over the ADE API"),
    ("POST", "/api/v1/runs/{run_id}/memory/retrieval-pack", "no run-scoped retrieval pack; composed packs are served by /context-pack"),
    ("GET", "/api/v1/operations/release-readiness", "no release-readiness report; Storage & recovery shows the latest backup and proven restore"),
    ("POST", "/api/v1/operations/retention/run", "backups keep the configured number of archives after each run; there is no separate retention sweep"),
    ("*", "/api/v1/providers/", "provider keys are held once per account through /api/memory/v1/settings/model-credentials; vendor key routes are not ported"),
    ("POST", "/api/v1/secrets", "per-project provider keys are retired; replace the account key with PUT /api/memory/v1/settings/model-credentials/{provider}"),
    ("*", "/api/memory/v1/setup/", "controls.v1 extension (guided setup) is deferred (orchestration/DEFERRED.md)"),
    ("*", "/api/memory/v1/receipts/", "receipts are answered only during closed preparation"),
];
pub(super) fn withdrawn(route: &Route) -> bool {
    WITHDRAWN.iter().any(|(method, source, _)| {
        (*method == "*" || *method == route.method)
            && (route.source == *source
                || (source.ends_with('/') && route.source.starts_with(source)))
    })
}
pub(super) fn registry() -> &'static [Route] {
    static ROUTES: OnceLock<Vec<Route>> = OnceLock::new();
    ROUTES
        .get_or_init(|| serde_json::from_str(include_str!("routes.json")).expect("memory registry"))
}
impl Route {
    pub fn operation(&self) -> String {
        format!("{} {}", self.method, self.source)
    }
    pub fn mutation(&self) -> bool {
        self.method != "GET"
    }
    pub fn effect(&self, body: &Value) -> bool {
        if self.kind == "recall" || self.kind == "operational" {
            return false;
        }
        if self.kind == "mcp" {
            return super::mcp::tool(body)
                .is_some_and(|t| !matches!(t, "recall" | "memory.promotion_status"));
        }
        self.mutation()
    }
    pub fn actual_source(&self, path: &str) -> Option<String> {
        let expected: Vec<_> = self.path.split('/').collect();
        let actual: Vec<_> = path.split('/').collect();
        if expected.len() != actual.len() {
            return None;
        }
        let mut source = self.source.clone();
        for (e, a) in expected.into_iter().zip(actual) {
            if e.starts_with('{') {
                let decoded = percent_encoding::percent_decode_str(a).decode_utf8().ok()?;
                if decoded == "."
                    || decoded == ".."
                    || decoded.contains(['\\', '\0', '%'])
                    || (e != "{memory_path}" && decoded.contains('/'))
                {
                    return None;
                }
                if a.is_empty()
                    || a.len() > 256
                    || a == "."
                    || a == ".."
                    || !a
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"-_.%".contains(&c))
                {
                    return None;
                }
                source = source.replace(e, a);
            } else if e != a {
                return None;
            }
        }
        Some(source)
    }
}

/// Discovery and scope applicability do not add grants. All nested tool arguments
/// and query selectors are checked before even the negotiation request is sent.
pub(super) fn selectors(scope: &Scope, body: &Value) -> Result<(), Failure> {
    match body {
        Value::Array(v) => {
            for value in v {
                selectors(scope, value)?;
            }
        }
        Value::Object(map) => {
            for (key, value) in map {
                let expected = match key.as_str() {
                    "tenant_id" => Some(scope.tenant_id.to_string()),
                    "actor_id" => Some(scope.actor_id.to_string()),
                    "owner_id" => Some(scope.upstream_owner_id.clone()),
                    "project_id" | "scope_id" => Some(scope.upstream_project_id.clone()),
                    "repository_id" => {
                        Some(scope.repository_id.ok_or_else(Failure::denied)?.to_string())
                    }
                    "scope_type" => Some(scope.scope_type.clone()),
                    "binding_id" => Some(scope.binding_id.to_string()),
                    "authority_epoch" | "policy_epochs" | "permission_revision" | "actor_kind" => {
                        return Err(Failure::denied())
                    }
                    _ => None,
                };
                if key == "trust_tier" && scope.actor_kind == ActorKind::Agent {
                    return Err(Failure::denied());
                }
                if expected.is_some_and(|e| value.as_str() != Some(e.as_str())) {
                    return Err(Failure::denied());
                }
                if matches!(key.as_str(), "sensitivity" | "sensitivities") {
                    let allowed = |v: &Value| {
                        v.as_str()
                            .is_some_and(|v| scope.sensitivities.iter().any(|s| s == v))
                    };
                    if !value
                        .as_array()
                        .map(|v| v.iter().all(allowed))
                        .unwrap_or_else(|| allowed(value))
                    {
                        return Err(Failure::denied());
                    }
                }
                selectors(scope, value)?;
            }
        }
        _ => (),
    }
    Ok(())
}

pub(super) fn authorize(
    route: &Route,
    scope: &Scope,
    body: &Value,
    fence: Option<&Fence>,
) -> Result<(), Failure> {
    if route.path == "/controls/capabilities" {
        return Ok(());
    }
    let has = |cap: &str| scope.capabilities.iter().any(|c| c == cap);
    let mut cap = route.capability.as_str();
    let mut kind = route.kind.as_str();
    if cap == "mcp" {
        if route.method == "GET" {
            return if has("recall") {
                Ok(())
            } else {
                Err(Failure::denied())
            };
        }
        if body.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Err(Failure::invalid());
        }
        if body.get("id").is_some_and(|id| {
            !(id.is_null()
                || id.is_i64()
                || id.is_u64()
                || id.as_str().is_some_and(|s| s.len() <= 256))
        }) {
            return Err(Failure::invalid());
        }
        let method = body
            .get("method")
            .and_then(Value::as_str)
            .ok_or_else(Failure::invalid)?;
        match method {
            "initialize" | "notifications/initialized" | "tools/list" | "ping" => {
                return if has("recall") {
                    Ok(())
                } else {
                    Err(Failure::denied())
                }
            }
            _ => {
                cap = super::mcp::tool(body).ok_or_else(|| {
                    Failure::new(axum::http::StatusCode::BAD_REQUEST, "method_not_found")
                })?;
                if ![
                    "recall",
                    "remember",
                    "correct",
                    "forget",
                    "memory.mark_useful",
                    "memory.request_promotion",
                    "memory.promotion_status",
                    "memory.execute_promotion",
                ]
                .contains(&cap)
                {
                    return Err(Failure::new(
                        axum::http::StatusCode::BAD_REQUEST,
                        "method_not_found",
                    ));
                }
                if (route.path.contains("read-only") || scope.read_only) && cap != "recall" {
                    return Err(Failure::denied());
                }
                kind = if cap == "recall" || cap == "memory.promotion_status" {
                    "recall"
                } else {
                    "learning"
                };
            }
        }
    }
    match cap {
        "data.preview" => {
            cap = match body.get("operation").and_then(Value::as_str) {
                Some("export") => "memory.export",
                Some("erase") => "memory.erase",
                _ => return Err(Failure::invalid()),
            }
        }
        "data.job" => {
            if !has("memory.export") && !has("memory.erase") {
                return Err(Failure::denied());
            }
            cap = "";
        }
        "setup" => {
            // Full draft may contain any section; no partial privilege inference.
            if ![
                "memory.manage_models",
                "memory.manage_clients",
                "memory.manage_recovery",
            ]
            .iter()
            .all(|c| has(c))
            {
                return Err(Failure::denied());
            }
            cap = "";
        }
        "receipt" => {
            cap = "";
            kind = "receipt";
        } // Adapter checks original actor/operation.
        _ => (),
    }
    if !cap.is_empty() && !has(cap) {
        return Err(Failure::denied());
    }
    if scope.actor_kind == ActorKind::Agent
        && (kind == "management" || cap.starts_with("memory.manage"))
    {
        return Err(Failure::denied());
    }
    if scope.read_only && (kind == "learning" || (kind == "management" && route.mutation())) {
        return Err(Failure::denied());
    }
    if route.path.ends_with("/replays") && !has("recall") {
        return Err(Failure::denied());
    }
    if let Some(f) = fence {
        if (kind == "recall" && f.mode == Mode::Off)
            || (kind == "learning" && (f.mode != Mode::Learn || f.paused))
        {
            return Err(Failure::new(
                axum::http::StatusCode::FORBIDDEN,
                "policy_denied",
            ));
        }
    }
    selectors(scope, body)
}

pub(super) fn discoverable(route: &Route, scope: &Scope, fence: &Fence) -> bool {
    let has = |cap: &str| scope.capabilities.iter().any(|c| c == cap);
    if route.capability == "mcp" {
        return scope.capabilities.iter().any(|c| {
            matches!(
                c.as_str(),
                "recall"
                    | "remember"
                    | "correct"
                    | "forget"
                    | "memory.mark_useful"
                    | "memory.request_promotion"
                    | "memory.promotion_status"
                    | "memory.execute_promotion"
            )
        });
    }
    if route.capability == "data.preview" {
        return scope.actor_kind == ActorKind::Owner
            && !scope.read_only
            && (has("memory.export") || has("memory.erase"));
    }
    authorize(route, scope, &Value::Null, Some(fence)).is_ok()
}
