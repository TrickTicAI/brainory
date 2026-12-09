use super::*;
use catalog::Route;
use store::Binding;

#[allow(clippy::too_many_arguments)]
pub(super) async fn run(
    s: &Bridge,
    peer: SocketAddr,
    headers: &HeaderMap,
    route: &Route,
    b: &Binding,
    source: &str,
    query: Option<&str>,
    body: Value,
    id: Uuid,
) -> Result<Response, Failure> {
    let effect = route.effect(&body);
    let future = execute(s, peer, headers, route, b, source, query, body, id);
    tokio::time::timeout(s.timeout, future).await.map_err(|_| {
        Failure::new(
            StatusCode::SERVICE_UNAVAILABLE,
            if effect {
                "outcome_unknown"
            } else {
                "unavailable"
            },
        )
    })?
}

#[allow(clippy::too_many_arguments)]
async fn execute(
    s: &Bridge,
    peer: SocketAddr,
    headers: &HeaderMap,
    route: &Route,
    b: &Binding,
    source: &str,
    query: Option<&str>,
    body: Value,
    id: Uuid,
) -> Result<Response, Failure> {
    let effect = route.effect(&body);
    let version = headers
        .get("x-memory-contract")
        .and_then(|h| h.to_str().ok());
    if version.is_some_and(|v| v != FACADE_VERSION) {
        return Err(Failure::new(StatusCode::BAD_REQUEST, "unsupported_version"));
    }
    catalog::authorize(route, &b.scope, &body, None)?;
    if let Some(query) = query {
        if query.len() > 8192 {
            return Err(Failure::invalid());
        }
        // Decode every occurrence; duplicate scope keys cannot shadow one another.
        let url = reqwest::Url::parse(&format!("http://127.0.0.1/?{query}"))
            .map_err(|_| Failure::invalid())?;
        for (key, value) in url.query_pairs() {
            catalog::selectors(&b.scope, &json!({key.as_ref():value.as_ref()}))?;
        }
    }
    let capability_query = route.path == "/controls/capabilities";
    let credential = match credentials::load(&s.credentials, b.credential_id) {
        Ok(c) => c,
        Err(_) if capability_query => {
            return Ok(unavailable_caps(
                b,
                id,
                "unconfigured",
                "credential_unavailable",
            ))
        }
        Err(f) => return Err(f),
    };
    let client = transport::client(s.timeout)?;
    let caps = match transport::negotiate(&client, b, &credential.0).await {
        Ok(c) => c,
        Err(f) if capability_query => {
            return Ok(unavailable_caps(
                b,
                id,
                if f.code == "coverage_incomplete" {
                    "unsupported"
                } else {
                    "unavailable"
                },
                f.code,
            ))
        }
        Err(f) => return Err(f),
    };
    if capability_query {
        recheck(s, peer, headers, b).await?;
        let operations: Vec<_> = catalog::registry()
            .iter()
            .filter(|r| caps.operations.contains(&r.operation()))
            .filter(|r| {
                (!r.extension
                    || r.path == "/receipts/{id}"
                    || caps.controls_version.as_deref() == Some(CONTROLS_VERSION))
                    && catalog::discoverable(r, &b.scope, &caps.fence)
            })
            .map(|r| r.operation())
            .collect();
        return Ok(Json(json!({"contract_version":FACADE_VERSION,"controls_version":caps.controls_version,"request_id":id,"scope":b.scope,"fence":caps.fence,"operations":operations,"coverage":caps.coverage,"coverage_complete":transport::coverage(&caps),"expires_at":caps.expires_at})).into_response());
    }
    if !caps.operations.contains(&route.operation())
        || (route.extension
            && route.path != "/receipts/{id}"
            && caps.controls_version.as_deref() != Some(CONTROLS_VERSION))
    {
        return Err(Failure::unsupported());
    }
    catalog::authorize(route, &b.scope, &body, Some(&caps.fence))?;
    let mut idempotency = None;
    if effect {
        if version != Some(FACADE_VERSION) {
            return Err(Failure::new(StatusCode::BAD_REQUEST, "unsupported_version"));
        }
        let key = headers
            .get("idempotency-key")
            .and_then(|h| h.to_str().ok())
            .ok_or_else(Failure::invalid)?;
        if !(1..=128).contains(&key.len())
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
        {
            return Err(Failure::invalid());
        }
        let epochs: Vec<i64> = headers
            .get("x-memory-policy-epochs")
            .and_then(|h| h.to_str().ok())
            .and_then(|h| serde_json::from_str(h).ok())
            .ok_or_else(Failure::changed)?;
        if epochs != caps.fence.policy_epochs {
            return Err(Failure::changed());
        }
        idempotency = Some(key.to_owned());
    }
    if !effect {
        if let Some(key) = headers.get("idempotency-key") {
            let key = key.to_str().map_err(|_| Failure::invalid())?;
            if !(1..=128).contains(&key.len())
                || !key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
            {
                return Err(Failure::invalid());
            }
            idempotency = Some(key.to_owned());
        }
    }
    let expected = headers
        .get(header::IF_MATCH)
        .and_then(|h| h.to_str().ok())
        .map(str::to_owned);
    if matches!(route.method.as_str(), "PUT" | "PATCH")
        && expected.is_none()
        && body.get("expected_revision").is_none()
    {
        return Err(Failure::new(StatusCode::CONFLICT, "revision_conflict"));
    }
    if expected.as_ref().is_some_and(|s| s.len() > 256) {
        return Err(Failure::invalid());
    }
    let request = Dispatch {
        contract_version: ADAPTER_VERSION.into(),
        request_id: id,
        scope: b.scope.clone(),
        fence: caps.fence.clone(),
        method: route.method.clone(),
        path: source.into(),
        query: query.map(str::to_owned),
        body,
        idempotency_key: idempotency,
        expected_revision: expected,
        stream_cursor: None,
    };
    store::audit(&s.app.db, b, id, &route.operation(), "admitted").await?;
    recheck(s, peer, headers, b).await?;
    let reply = transport::dispatch(&client, b, &credential.0, &request)
        .await
        .map_err(|f| {
            if effect && f.code == "unavailable" {
                Failure::new(StatusCode::SERVICE_UNAVAILABLE, "outcome_unknown")
            } else {
                f
            }
        })?;
    recheck(s, peer, headers, b).await?;
    let current = transport::negotiate(&client, b, &credential.0).await?;
    if reply.fence != current.fence {
        return Err(Failure::changed());
    }
    // A policy edit may legitimately advance the fence; every other response
    // must still match the original admission, including recall/cache results.
    if route.path != "/controls/policy" && current.fence != caps.fence {
        return Err(Failure::changed());
    }
    catalog::authorize(route, &b.scope, &request.body, Some(&current.fence))?;
    if effect && reply.status < 300 && reply.receipt_id.is_none() {
        return Err(Failure::upstream());
    }
    let mut status = StatusCode::from_u16(reply.status).map_err(|_| Failure::upstream())?;
    if route.path == "/data/downloads/{handle}" && status.is_success() {
        return super::download::response(
            s.clone(),
            peer,
            headers.clone(),
            b.clone(),
            request,
            reply,
        );
    }
    if reply.download.is_some() {
        return Err(Failure::upstream());
    }
    let mut body = reply.body;
    if route.kind == "mcp" && status.is_success() {
        if route.method == "POST" {
            if body.get("id") != Some(request.body.get("id").unwrap_or(&Value::Null)) {
                return Err(Failure::upstream());
            }
            mcp::sanitize(&mut body)?;
        }
        if route.method == "GET"
            || request.body.get("method").and_then(Value::as_str) == Some("tools/list")
        {
            mcp::filter(
                &mut body,
                &b.scope,
                b.scope.read_only || route.path.contains("read-only"),
            );
        }
    }
    if status.is_client_error() || status.is_server_error() {
        // Only allow known safe codes. An authority/HTTP stack's free text can
        // contain tokens, SQL, URLs or private source content; never relay it.
        let code = body
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("unavailable");
        let safe = [
            "invalid_request",
            "unauthenticated",
            "capability_denied",
            "not_found",
            "revision_conflict",
            "idempotency_conflict",
            "authority_changed",
            "cursor_expired",
            "payload_too_large",
            "rate_limited",
            "unavailable",
            "feature_unconfigured",
            "provider_timeout",
            "request_timeout",
            "provider_unavailable",
            "internal",
            "snapshot_expired",
            "policy_denied",
            "policy_changed",
            "scope_changed",
            "preview_stale",
            "deletion_changed",
            "evidence_unavailable",
            "download_expired",
            "redaction_required",
            "budget_unbounded",
            "coverage_incomplete",
            "ledger_unavailable",
            "replay_unavailable",
            "outcome_unknown",
        ];
        body = json!({"code":if safe.contains(&code){code}else{"upstream_invalid_response"},"message":"Memory authority could not complete the request","request_id":id,"retryable":status.is_server_error()||status==StatusCode::TOO_MANY_REQUESTS});
    }
    if route.path == "/controls/policy" && route.method == "PUT" && status.is_success() {
        let mode = request.body.get("mode").and_then(Value::as_str);
        if (mode == Some("off") && current.fence.mode != Mode::Off)
            || (mode == Some("read_only") && current.fence.mode == Mode::Learn)
            || (request.body.get("paused").and_then(Value::as_bool) == Some(true)
                && !current.fence.paused)
        {
            return Err(Failure::upstream());
        }
        let complete = transport::coverage(&current);
        status = if complete {
            StatusCode::OK
        } else {
            StatusCode::ACCEPTED
        };
        body = json!({"result":body,"application":if complete{"enforced"}else{"pending"},"coverage":current.coverage,"fence":current.fence});
    }
    // Metadata goes in headers to preserve existing successful body/pagination
    // and JSON-RPC envelopes. No upstream headers/cookies are forwarded.
    let mut response = if status == StatusCode::NO_CONTENT {
        status.into_response()
    } else {
        (status, Json(body)).into_response()
    };
    for (name, value) in [
        ("x-memory-request-id", id.to_string()),
        (
            "x-memory-authority-epoch",
            b.scope.authority_epoch.to_string(),
        ),
        (
            "x-memory-policy-epochs",
            serde_json::to_string(&current.fence.policy_epochs).unwrap(),
        ),
        (
            "x-memory-permission-revision",
            current.fence.permission_revision.to_string(),
        ),
        (
            "x-memory-deletion-watermark",
            current.fence.deletion_watermark.to_string(),
        ),
    ] {
        response
            .headers_mut()
            .insert(name, value.parse().map_err(|_| Failure::upstream())?);
    }
    if let Some(receipt) = reply.receipt_id {
        response
            .headers_mut()
            .insert("x-memory-receipt-id", receipt.to_string().parse().unwrap());
    }
    if let Some(seconds) = reply.retry_after_seconds {
        response.headers_mut().insert(
            header::RETRY_AFTER,
            seconds.min(60).to_string().parse().unwrap(),
        );
    }
    Ok(response)
}
pub(super) async fn recheck(
    s: &Bridge,
    peer: SocketAddr,
    headers: &HeaderMap,
    b: &Binding,
) -> Result<(), Failure> {
    let p = identity::authenticate(&s.app, headers, peer).await?;
    let live = store::load(&s.app.db, &p, b.scope.binding_id).await?;
    if live.scope != b.scope || live.credential_id != b.credential_id || live.base_url != b.base_url
    {
        return Err(Failure::new(StatusCode::CONFLICT, "authority_changed"));
    }
    if !s.credentials.join(b.credential_id.to_string()).exists() {
        return Err(Failure::denied());
    }
    Ok(())
}
fn unavailable_caps(b: &Binding, id: Uuid, state: &str, reason: &str) -> Response {
    Json(json!({"contract_version":FACADE_VERSION,"controls_version":null,"request_id":id,"scope":b.scope,"operations":[],"coverage":[],"coverage_complete":false,"state":state,"reason":reason})).into_response()
}
