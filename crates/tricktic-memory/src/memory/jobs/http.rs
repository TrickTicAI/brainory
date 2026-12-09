//! Owned adapter seam. Production facade negotiation still excludes these
//! operations until EX-CORE-28/29/31 qualification and authority activation.
use super::*;
use memory_protocol::memory::{Dispatch, DispatchReply, ADAPTER_VERSION};
impl Worker {
    pub async fn dispatch(&self, r: Dispatch) -> DispatchReply {
        let result = self.dispatch_inner(&r).await;
        let (status, body, receipt_id) = match result {
            Ok(receipt) => (
                200,
                serde_json::to_value(&receipt).expect("receipt serializes"),
                Some(receipt.id),
            ),
            Err(e) => {
                let (status, code, message) = match e {
                    Error::NotFound => (404, "not_found", "Memory work is unavailable."),
                    Error::Denied => (
                        403,
                        "policy_denied",
                        "Current memory policy does not allow this action.",
                    ),
                    Error::Conflict | Error::Lease => (
                        409,
                        "revision_conflict",
                        "Memory work changed. Refresh its status before retrying.",
                    ),
                    Error::Invalid => (
                        400,
                        "invalid_request",
                        "A current job revision and valid request are required.",
                    ),
                    Error::Backpressure => (
                        429,
                        "queue_full",
                        "Memory work is at capacity. Try again later.",
                    ),
                    Error::Unavailable | Error::Transient => (
                        503,
                        "unavailable",
                        "This memory worker capability is unavailable.",
                    ),
                };
                (
                    status,
                    serde_json::json!({"code":code,"message":message,"request_id":r.request_id}),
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
            retry_after_seconds: if status == 429 { Some(5) } else { None },
            receipt_id,
            download: None,
        }
    }
    async fn dispatch_inner(&self, r: &Dispatch) -> Result<Receipt> {
        if r.contract_version != ADAPTER_VERSION
            || r.query.is_some()
            || r.stream_cursor.is_some()
            || !matches!(r.body, Value::Null) && r.body != serde_json::json!({})
        {
            return Err(Error::Invalid);
        }
        let tail = r.path.strip_prefix("/jobs/").ok_or(Error::NotFound)?;
        let parts: Vec<_> = tail.split('/').collect();
        let id = parts[0].parse::<Uuid>().map_err(|_| Error::NotFound)?;
        if r.method == "GET" && parts.len() == 1 {
            return self.status(&r.scope, &r.fence, id).await;
        }
        if r.method != "POST" || parts.len() != 2 {
            return Err(Error::NotFound);
        }
        if r.idempotency_key
            .as_deref()
            .is_none_or(|k| k.is_empty() || k.len() > 128)
        {
            return Err(Error::Invalid);
        }
        let revision = r
            .expected_revision
            .as_ref()
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|v| *v > 0)
            .ok_or(Error::Invalid)?;
        match parts[1] {
            "retry" => self.retry(&r.scope, &r.fence, id, revision).await,
            "cancel" => self.cancel(&r.scope, &r.fence, id, revision).await,
            _ => Err(Error::NotFound),
        }
    }
}
