use super::*;
use memory_protocol::memory::{Dispatch, DispatchReply, ADAPTER_VERSION};
impl Capture {
    pub async fn dispatch(&self, r: Dispatch) -> DispatchReply {
        let result = self.dispatch_inner(&r).await;
        let (status, body, receipt_id) = match result {
            Ok(v) => (
                200,
                v.clone(),
                v.get("id")
                    .and_then(Value::as_str)
                    .and_then(|s| s.parse().ok()),
            ),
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
                    json!({"code":code,"message":"Capture could not be admitted. Refresh the client policy and retry eligible work.","request_id":r.request_id,"retryable":status==503}),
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
            retry_after_seconds: None,
            receipt_id,
            download: None,
        }
    }
    async fn dispatch_inner(&self, r: &Dispatch) -> Result<Value> {
        if r.contract_version != ADAPTER_VERSION || r.query.is_some() || r.stream_cursor.is_some() {
            return Err(Error::Invalid);
        }
        match (r.method.as_str(), r.path.as_str()) {
            ("POST", "/capture/boundary") => Ok(serde_json::to_value(
                self.boundary(&r.scope, &r.fence, serde_json::from_value(r.body.clone())?)
                    .await?,
            )?),
            ("POST", "/working-set-handoff" | "/api/v1/memory/working-set-handoff") => {
                if r.idempotency_key
                    .as_ref()
                    .is_none_or(|k| k.is_empty() || k.len() > 128)
                {
                    return Err(Error::Invalid);
                }
                Ok(serde_json::to_value(
                    self.handoff_with_key(
                        &r.scope,
                        &r.fence,
                        serde_json::from_value(r.body.clone())?,
                        r.idempotency_key.as_deref().ok_or(Error::Invalid)?,
                    )
                    .await?,
                )?)
            }
            ("POST", path)
                if path.starts_with("/api/v1/runs/")
                    && path.ends_with("/memory/working-set-handoff") =>
            {
                let run = path
                    .trim_start_matches("/api/v1/runs/")
                    .trim_end_matches("/memory/working-set-handoff")
                    .parse::<Uuid>()
                    .map_err(|_| Error::Invalid)?;
                let h: Handoff = serde_json::from_value(r.body.clone())?;
                let mut a = self
                    .store
                    .access(&r.scope, &r.fence, "remember", true)
                    .await?;
                let permitted:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_capture_sources WHERE id=$1 AND binding_id=$2 AND actor_id=$3 AND run_id=$4)").bind(h.source_id).bind(r.scope.binding_id).bind(r.scope.actor_id).bind(run).fetch_one(&mut *a.tx).await?;
                if !permitted {
                    return Err(Error::NotFound);
                }
                a.commit().await?;
                Ok(serde_json::to_value(
                    self.handoff_with_key(
                        &r.scope,
                        &r.fence,
                        h,
                        r.idempotency_key.as_deref().ok_or(Error::Invalid)?,
                    )
                    .await?,
                )?)
            }
            ("POST", "/capture/finalize") => Ok(serde_json::to_value(
                self.finalize_with_key(
                    &r.scope,
                    &r.fence,
                    r.body
                        .get("source_id")
                        .and_then(Value::as_str)
                        .ok_or(Error::Invalid)?
                        .parse()
                        .map_err(|_| Error::Invalid)?,
                    Some(r.idempotency_key.as_deref().ok_or(Error::Invalid)?),
                )
                .await?,
            )?),
            ("GET", path) if path.starts_with("/capture/capabilities/") => {
                self.capabilities(
                    &r.scope,
                    &r.fence,
                    path.trim_start_matches("/capture/capabilities/")
                        .parse()
                        .map_err(|_| Error::Invalid)?,
                )
                .await
            }
            _ => Err(Error::Unavailable),
        }
    }
}
