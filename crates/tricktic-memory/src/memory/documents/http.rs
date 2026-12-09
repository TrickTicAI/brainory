use super::*;
use memory_protocol::memory::{Dispatch, DispatchReply, ADAPTER_VERSION};
use serde_json::json;

impl Documents {
    pub async fn dispatch(&self, r: Dispatch) -> DispatchReply {
        let result = self.dispatch_inner(&r).await;
        let (status, body, receipt_id) = match result {
            Ok(v) => {
                let id = v
                    .get("id")
                    .and_then(Value::as_str)
                    .and_then(|s| s.parse().ok());
                (200, v, id)
            }
            Err(e) => {
                let (status, code, message) = match e {
                    Error::Denied => (403,"policy_denied","Current memory policy, source exclusion or erasure fence denies this document."),
                    Error::Conflict | Error::Expired => (409,"policy_changed","The document or memory policy changed. Refresh admission and retry the identical request."),
                    Error::Invalid => (400,"invalid_request","The document failed size, format or complete secret validation."),
                    Error::NotFound => (404,"not_found","The document source is unavailable."),
                    _ => (503,"unavailable","Document intake is unavailable. Retry the identical request."),
                };
                (
                    status,
                    json!({"code":code,"message":message,"request_id":r.request_id,"retryable":status==503}),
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
            ("POST", "/api/memory/v1/documents/admission") => {
                self.admit(&r.scope, &r.fence, serde_json::from_value(r.body.clone())?)
                    .await
            }
            ("POST", "/api/memory/v1/documents/ingest") => {
                let key = r.idempotency_key.as_deref().ok_or(Error::Invalid)?;
                Ok(serde_json::to_value(
                    self.ingest(
                        &r.scope,
                        &r.fence,
                        key,
                        serde_json::from_value(r.body.clone())?,
                    )
                    .await?,
                )?)
            }
            _ => Err(Error::Unavailable),
        }
    }
}
