//! EX-67: the delivery and write ledgers, the scoreboard, alarm settings and
//! replay inspection. Grants and the Fence are checked by `execute_as` and
//! again by each store access.
use super::*;

const LEDGERS: [&str; 3] = [
    "/api/v1/memory/injections",
    "/api/v1/memory/write-decisions",
    "/api/v1/memory/scoreboard",
];
const HEALTH_CONFIG: &str = "/api/v1/memory/health/config";
const REPLAYS: &str = "/api/memory/v1/recall-replays/";

pub(super) fn handles(path: &str) -> bool {
    LEDGERS.contains(&path) || path == HEALTH_CONFIG || path.starts_with(REPLAYS)
}
/// The routes here that change state; a fixture process admits them too.
pub(super) fn mutation(path: &str) -> bool {
    path == HEALTH_CONFIG || (path.starts_with(REPLAYS) && path.ends_with("/cancel"))
}

/// The revision the caller saw, from `If-Match` or `expected_revision`;
/// when both are sent they must agree.
fn expected(r: &Dispatch, minimum: i64) -> Result<i64, Failure> {
    let body = match r.body.get("expected_revision") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_i64().ok_or_else(Failure::invalid)?),
    };
    let header = r
        .expected_revision
        .as_deref()
        .map(|v| v.trim_matches('"').parse::<i64>())
        .transpose()
        .map_err(|_| Failure::invalid())?;
    if body.zip(header).is_some_and(|(a, b)| a != b) {
        return Err(Failure::changed());
    }
    body.or(header)
        .filter(|v| *v >= minimum)
        .ok_or_else(Failure::invalid)
}

pub(super) async fn dispatch(a: &Authority, r: Dispatch) -> Result<DispatchReply, Failure> {
    let insight = super::super::insight::Insight::new(a.store.clone());
    let quality = super::super::quality::Quality::new(a.store.clone());
    let (s, f, q) = (&r.scope, &r.fence, r.query.as_deref());
    let body = match (r.method.as_str(), r.path.as_str()) {
        ("GET", "/api/v1/memory/injections") => insight.injections(s, f, q).await,
        ("GET", "/api/v1/memory/write-decisions") => insight.write_decisions(s, f, q).await,
        ("GET", "/api/v1/memory/scoreboard") => insight.scoreboard(s, f, q).await,
        ("PUT", HEALTH_CONFIG) => {
            if q.is_some_and(|q| !q.is_empty()) {
                return Err(Failure::invalid());
            }
            let revision = expected(&r, 0)?;
            let change = serde_json::from_value(r.body.clone()).map_err(|_| Failure::invalid())?;
            super::super::health::Health::new(a.store.clone())
                .configure(s, f, revision, change)
                .await
        }
        (method, path) => {
            let rest = path.strip_prefix(REPLAYS).ok_or_else(Failure::invalid)?;
            if q.is_some_and(|q| !q.is_empty()) {
                return Err(Failure::invalid());
            }
            match (method, rest.split('/').collect::<Vec<_>>().as_slice()) {
                ("GET", [id]) => {
                    let id = id.parse().map_err(|_| Failure::invalid())?;
                    quality.replay_status(s, f, id).await
                }
                ("POST", [id, "cancel"]) => {
                    let id = id.parse().map_err(|_| Failure::invalid())?;
                    if r.body
                        .as_object()
                        .is_some_and(|o| o.keys().any(|k| k != "expected_revision"))
                        || !(r.body.is_null() || r.body.is_object())
                    {
                        return Err(Failure::invalid());
                    }
                    let revision = expected(&r, 1)?;
                    quality.cancel_replay(s, f, id, revision).await
                }
                _ => return Err(Failure::invalid()),
            }
        }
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
