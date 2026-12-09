//! EX-63: the Storage & recovery routes (`/api/v1/operations/backups...`), in
//! the shapes `apps/settings/src/memory/backups` reads. The catalog has already
//! required `memory.manage_recovery` from an owner; the worker does the work.
use super::*;
use crate::memory::safety::{
    self,
    backups::{Backups, Configuration},
};
use std::sync::Arc;

pub(super) fn failure(error: safety::Error) -> Failure {
    use safety::Error as E;
    match error {
        E::Unavailable => Failure::unavailable(),
        E::Invalid(code) => Failure::new(StatusCode::BAD_REQUEST, code),
        E::Conflict(code) => Failure::new(StatusCode::CONFLICT, code),
        E::NotFound => Failure::new(StatusCode::NOT_FOUND, "not_found"),
        E::Denied => Failure::denied(),
        E::Forbidden(code) => Failure::new(StatusCode::FORBIDDEN, code),
        E::Gone(code) => Failure::new(StatusCode::GONE, code),
        E::Unconfigured(_) => Failure::new(StatusCode::SERVICE_UNAVAILABLE, "feature_unconfigured"),
    }
}

/// The revision in `If-Match` (the screen sends `"3"`), when present.
pub(super) fn if_match(r: &Dispatch) -> Result<Option<i64>, Failure> {
    r.expected_revision
        .as_deref()
        .map(|v| v.trim().trim_matches('"').parse::<i64>())
        .transpose()
        .map_err(|_| Failure::invalid())
}

/// `limit` is the only query a list takes: 1 to 50, 25 by default.
pub(super) fn limit(r: &Dispatch) -> Result<i64, Failure> {
    let mut limit = 25;
    if let Some(query) = r.query.as_deref().filter(|q| !q.is_empty()) {
        let url = reqwest::Url::parse(&format!("http://fixture.invalid/?{query}"))
            .map_err(|_| Failure::invalid())?;
        for (key, value) in url.query_pairs() {
            if key != "limit" {
                return Err(Failure::invalid());
            }
            limit = value.parse().map_err(|_| Failure::invalid())?;
        }
    }
    if !(1..=50).contains(&limit) {
        return Err(Failure::invalid());
    }
    Ok(limit)
}

pub(super) fn reply(r: &Dispatch, status: u16, body: Value) -> DispatchReply {
    DispatchReply {
        contract_version: ADAPTER_VERSION.into(),
        request_id: r.request_id,
        scope: r.scope.clone(),
        fence: r.fence.clone(),
        status,
        body,
        retry_after_seconds: None,
        receipt_id: None,
        download: None,
    }
}

/// An action button posts `{}`; nothing else is accepted.
fn empty(body: &Value) -> Result<(), Failure> {
    match body {
        Value::Null => Ok(()),
        Value::Object(map) if map.is_empty() => Ok(()),
        _ => Err(Failure::invalid()),
    }
}

impl Authority {
    /// This process's data-safety configuration.
    pub(super) fn safety(&self) -> Arc<safety::Settings> {
        self.safety.clone().unwrap_or_else(|| {
            Arc::new(safety::Settings::from_env(
                None,
                self.providers.as_ref().map(|p| p.custody()),
            ))
        })
    }
}

pub(super) async fn dispatch(a: &Authority, r: Dispatch) -> Result<DispatchReply, Failure> {
    let rest = r
        .path
        .strip_prefix("/api/v1/operations/backups")
        .ok_or_else(Failure::invalid)?;
    let tenant = r.scope.tenant_id;
    let backups = Backups::new(a.pool.clone(), a.safety());
    let expected = if_match(&r)?;
    let no_query = || {
        if r.query.as_deref().is_some_and(|q| !q.is_empty()) {
            Err(Failure::invalid())
        } else {
            Ok(())
        }
    };
    let parts: Vec<&str> = rest.split('/').collect();
    let (status, body) = match (r.method.as_str(), parts.as_slice()) {
        ("GET", [""]) => (200, backups.history(tenant, limit(&r)?).await),
        ("POST", [""]) => {
            // Records an archive the operator script made, by its manifest.
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Record {
                manifest: String,
            }
            let input: Record =
                serde_json::from_value(r.body.clone()).map_err(|_| Failure::invalid())?;
            (
                202,
                backups.queue(tenant, expected, Some(input.manifest)).await,
            )
        }
        ("GET", ["", "config"]) => {
            no_query()?;
            (200, backups.view(tenant).await)
        }
        ("PUT", ["", "config"]) => {
            no_query()?;
            let input: Configuration =
                serde_json::from_value(r.body.clone()).map_err(|_| Failure::invalid())?;
            let expected = expected.ok_or_else(|| {
                Failure::new(StatusCode::PRECONDITION_REQUIRED, "revision_required")
            })?;
            (200, backups.save(tenant, expected, input).await)
        }
        ("POST", ["", "run"]) => {
            empty(&r.body)?;
            (202, backups.queue(tenant, expected, None).await)
        }
        ("POST", ["", "test-connection"]) => {
            empty(&r.body)?;
            (200, backups.test_connection(tenant, expected).await)
        }
        ("POST", ["", id, "restore-verified"]) => {
            empty(&r.body)?;
            let id: Uuid = id
                .parse()
                .map_err(|_| Failure::new(StatusCode::NOT_FOUND, "not_found"))?;
            (202, backups.queue_proof(tenant, id).await)
        }
        _ => return Err(Failure::invalid()),
    };
    Ok(reply(&r, status, body.map_err(failure)?))
}
