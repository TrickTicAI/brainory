use super::*;
use crate::memory::store::items::Confirmation;
use memory_protocol::memory::{Dispatch, DispatchReply, ADAPTER_VERSION};
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Apply {
    input: Input,
    confirmation: Option<Confirmation>,
}
impl LocalSync {
    pub async fn dispatch(&self, r: Dispatch) -> DispatchReply {
        let result = self.dispatch_inner(&r).await;
        let (status, body) = match result {
            Ok(v) => (200, v),
            Err(e) => {
                let (status, code, message) = match e {
                    Error::Denied => (
                        403,
                        "policy_denied",
                        "Local sync is excluded, disabled or requires owner review.",
                    ),
                    Error::NotFound => (
                        404,
                        "not_found",
                        "The attested local source is unavailable.",
                    ),
                    Error::Conflict | Error::Expired => (
                        409,
                        "review_changed",
                        "Source, scope, policy or preview changed. Review the current file again.",
                    ),
                    Error::Invalid => (
                        400,
                        "invalid_request",
                        "The local memory failed complete validation.",
                    ),
                    _ => (
                        503,
                        "unavailable",
                        "Local sync is unavailable. Keep its private path receipt and retry.",
                    ),
                };
                (
                    status,
                    json!({"code":code,"message":message,"request_id":r.request_id,"retryable":status==503}),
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
            receipt_id: None,
            download: None,
            retry_after_seconds: None,
        }
    }
    async fn dispatch_inner(&self, r: &Dispatch) -> Result<Value> {
        if r.contract_version != ADAPTER_VERSION || r.query.is_some() || r.stream_cursor.is_some() {
            return Err(Error::Invalid);
        }
        match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/api/memory/v1/local-sync/roots") => self.roots(&r.scope, &r.fence).await,
            ("POST", "/api/memory/v1/local-sync/admission") => {
                self.admit(&r.scope, &r.fence, serde_json::from_value(r.body.clone())?)
                    .await
            }
            ("POST", "/api/memory/v1/local-sync/paths") => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Root {
                    root_id: Uuid,
                }
                let p: Root = serde_json::from_value(r.body.clone())?;
                self.paths(&r.scope, &r.fence, p.root_id).await
            }
            ("POST", "/api/memory/v1/local-sync/preview") => Ok(serde_json::to_value(
                self.preview(&r.scope, &r.fence, serde_json::from_value(r.body.clone())?)
                    .await?,
            )?),
            ("POST", "/api/memory/v1/local-sync/apply") => {
                let p: Apply = serde_json::from_value(r.body.clone())?;
                Ok(serde_json::to_value(
                    self.apply(
                        &r.scope,
                        &r.fence,
                        r.idempotency_key.as_deref().ok_or(Error::Invalid)?,
                        p.input,
                        p.confirmation,
                    )
                    .await?,
                )?)
            }
            _ => Err(Error::Unavailable),
        }
    }
}
