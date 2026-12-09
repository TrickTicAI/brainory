//! Existing negotiated EX-CORE-08 routes; never return bearer material.
use super::*;
use memory_protocol::memory::{Dispatch, DispatchReply, ADAPTER_VERSION};

/// The fixed connection step the settings site shows. Every install links the
/// client at this path, including hosts upgraded from the earlier names.
const CONNECTION_COMMAND: &str = "claude mcp add --scope user tricktic-memory -- python3 \"$HOME/.local/share/tricktic-memory/memory-client/tricktic_memory_mcp.py\"";

impl Fleet {
    pub async fn dispatch(&self, r: Dispatch) -> DispatchReply {
        let result = self.dispatch_inner(&r).await;
        dispatch_reply(r, result)
    }

    async fn dispatch_inner(&self, r: &Dispatch) -> Result<(Value, Option<Uuid>)> {
        if r.contract_version != ADAPTER_VERSION
            || r.stream_cursor.is_some()
            || r.query.as_deref().is_some_and(|q| q != "limit=50")
        {
            return Err(Error::Invalid);
        }
        let path = r
            .path
            .strip_prefix("/api/v1")
            .or_else(|| r.path.strip_prefix("/api/memory/v1"))
            .unwrap_or(&r.path);
        if r.method == "GET" && path == "/hosts" {
            return Ok((self.hosts(&r.scope, &r.fence).await?, None));
        }
        let parts: Vec<_> = path.trim_matches('/').split('/').collect();
        if r.method == "GET" && parts.len() == 2 && parts[0] == "receipts" {
            let id = parts[1].parse().map_err(|_| Error::Invalid)?;
            return Ok((self.receipt(&r.scope, &r.fence, id).await?, Some(id)));
        }
        if parts.len() < 3 || parts[0] != "hosts" || parts[2] != "memory-client" {
            return Err(Error::Unavailable);
        }
        let host = parts[1].parse().map_err(|_| Error::Invalid)?;
        if r.method == "GET" && parts.len() == 3 {
            return Ok((self.status(&r.scope, &r.fence, host).await?, None));
        }
        if r.method == "GET" && parts.len() == 4 && parts[3] == "connection-snippet" {
            self.status(&r.scope, &r.fence, host).await?;
            return Ok((
                json!({"schema_version":"memory-client-mcp-connection/v1","host_id":host,
                "claude_cli_command":CONNECTION_COMMAND}),
                None,
            ));
        }
        if r.method == "POST" && parts.len() == 4 {
            let revision = r
                .expected_revision
                .as_ref()
                .ok_or(Error::Invalid)?
                .trim_matches('"')
                .parse()
                .map_err(|_| Error::Invalid)?;
            if parts[3] == "verify" {
                let result = self
                    .verify(
                        &r.scope,
                        &r.fence,
                        host,
                        revision,
                        r.idempotency_key.as_deref().ok_or(Error::Invalid)?,
                    )
                    .await?;
                let id = result["id"].as_str().and_then(|s| s.parse().ok());
                return Ok((result, id));
            }
            let action: Action = serde_json::from_value(json!(parts[3]))?;
            if !r.body.is_null()
                && r.body.as_object().is_none_or(|o| {
                    o.keys()
                        .any(|k| !matches!(k.as_str(), "expected_revision" | "policy_epochs"))
                })
            {
                return Err(Error::Invalid);
            }
            let id = self
                .request(
                    &r.scope,
                    &r.fence,
                    host,
                    action,
                    revision,
                    r.idempotency_key.as_deref().ok_or(Error::Invalid)?,
                )
                .await?;
            return Ok((self.receipt(&r.scope, &r.fence, id).await?, Some(id)));
        }
        Err(Error::Unavailable)
    }
}

fn dispatch_reply(r: Dispatch, result: Result<(Value, Option<Uuid>)>) -> DispatchReply {
    let (status, body, receipt) = match result {
        Ok((v, id)) => (200, v, id),
        Err(e) => {
            let (status, code) = match e {
                Error::Denied => (403, "policy_denied"),
                Error::NotFound => (404, "not_found"),
                Error::Conflict | Error::Expired => (409, "revision_conflict"),
                Error::Invalid => (400, "invalid_request"),
                _ => (503, "unavailable"),
            };
            (
                status,
                json!({"code":code,"message":"Refresh the intended client account and retry the failed step.","retryable":status==503}),
                None,
            )
        }
    };
    DispatchReply {
        contract_version: ADAPTER_VERSION.into(),
        request_id: r.request_id,
        scope: r.scope,
        fence: r.fence,
        status,
        body,
        receipt_id: receipt,
        retry_after_seconds: None,
        download: None,
    }
}

impl Fleet {
    pub(in crate::memory) async fn prepare_dispatch(
        &self,
        r: Dispatch,
        service: crate::memory::store::items::ServiceIdentity,
    ) -> DispatchReply {
        let result = self.prepare_dispatch_inner(&r, service).await;
        dispatch_reply(r, result)
    }

    async fn prepare_dispatch_inner(
        &self,
        r: &Dispatch,
        service: crate::memory::store::items::ServiceIdentity,
    ) -> Result<(Value, Option<Uuid>)> {
        if r.contract_version != ADAPTER_VERSION
            || r.stream_cursor.is_some()
            || r.query.as_deref().is_some_and(|q| q != "limit=50")
        {
            return Err(Error::Invalid);
        }
        let path = r
            .path
            .strip_prefix("/api/v1")
            .or_else(|| r.path.strip_prefix("/api/memory/v1"))
            .unwrap_or(&r.path);
        let parts: Vec<_> = path.trim_matches('/').split('/').collect();
        // List/verify extensions require coverage that preparation cannot supply.
        if r.method == "GET" && parts.len() == 2 && parts[0] == "receipts" {
            let id = parts[1].parse().map_err(|_| Error::Invalid)?;
            let prepared = self
                .prepare_command(&r.scope, &r.fence, service, id)
                .await?;
            return Ok((prepared.receipt(id).await?, Some(id)));
        }
        if parts.len() < 3 || parts[0] != "hosts" || parts[2] != "memory-client" {
            return Err(Error::Unavailable);
        }
        let host = parts[1].parse().map_err(|_| Error::Invalid)?;
        if r.method == "GET" && parts.len() == 3 {
            return Ok((
                self.prepare_host(&r.scope, &r.fence, service, host)
                    .await?
                    .status()
                    .await?,
                None,
            ));
        }
        if r.method == "GET" && parts.len() == 4 && parts[3] == "connection-snippet" {
            self.prepare_host(&r.scope, &r.fence, service, host)
                .await?
                .status()
                .await?;
            return Ok((
                json!({"schema_version":"memory-client-mcp-connection/v1","host_id":host,
                "claude_cli_command":CONNECTION_COMMAND}),
                None,
            ));
        }
        if r.method == "POST" && parts.len() == 4 {
            if parts[3] == "verify" {
                return Err(Error::Unavailable);
            }
            let revision = r
                .expected_revision
                .as_ref()
                .ok_or(Error::Invalid)?
                .trim_matches('"')
                .parse()
                .map_err(|_| Error::Invalid)?;
            let action: Action = serde_json::from_value(json!(parts[3]))?;
            if !r.body.is_null()
                && r.body.as_object().is_none_or(|o| {
                    o.keys()
                        .any(|k| !matches!(k.as_str(), "expected_revision" | "policy_epochs"))
                })
            {
                return Err(Error::Invalid);
            }
            let id = self
                .prepare_host(&r.scope, &r.fence, service, host)
                .await?
                .request(
                    action,
                    revision,
                    r.idempotency_key.as_deref().ok_or(Error::Invalid)?,
                )
                .await?;
            // Re-admit the receipt after the command transaction. A lost reply
            // remains retryable through the same key; enqueue is not completion.
            let value = self
                .prepare_host(&r.scope, &r.fence, service, host)
                .await?
                .receipt(id)
                .await?;
            return Ok((value, Some(id)));
        }
        Err(Error::Unavailable)
    }
}
