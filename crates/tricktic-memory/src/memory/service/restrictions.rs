//! Separate restrictive-only preparation contract; never advertises the full
//! controls version or allows activation through the ordinary facade catalog.
use super::*;
use crate::memory::control_plane::{Controls, Restriction, VERSION};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    contract_version: String,
    request_id: Uuid,
    scope: Scope,
    fence: Fence,
    operation: Operation,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
    Inspect,
    Restrict { mode: Mode, paused: bool },
}

pub(super) async fn dispatch(
    State(a): State<Authority>,
    headers: HeaderMap,
    Json(r): Json<Request>,
) -> Result<Json<Value>, Failure> {
    if r.contract_version != VERSION || r.request_id.is_nil() {
        return Err(Failure::invalid());
    }
    let principal = a.principal(&headers, true).await?;
    let scope = principal.scope.clone();
    let fence = principal.fence.clone();
    if r.scope != scope || scope.actor_kind != ActorKind::Owner {
        return Err(Failure::denied());
    }
    if r.fence != fence {
        return Err(Failure::changed());
    }
    let controls = Controls::new(a.store.clone());
    let inspect = matches!(&r.operation, Operation::Inspect);
    let body = match r.operation {
        Operation::Inspect => json!(controls.inspect(&scope, &fence).await.map_err(failure)?),
        Operation::Restrict { mode, paused } => json!(controls
            .restrict(&scope, &fence, r.request_id, Restriction { mode, paused })
            .await
            .map_err(failure)?),
    };
    // Credential/grant revocation is checked again after the transaction. An
    // uncertain reply is retried with the original ID/body and a fresh fence.
    let current = a.principal(&headers, true).await?;
    if !current.same_credential(&principal)
        || current.scope != scope
        || (inspect && current.fence != fence)
    {
        return Err(Failure::changed());
    }
    Ok(Json(json!({
        "contract_version": VERSION,
        "request_id": r.request_id,
        "scope": scope,
        "admission_fence": fence,
        "observed_fence": current.fence,
        "body": body
    })))
}
