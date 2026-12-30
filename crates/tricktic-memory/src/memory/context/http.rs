use super::*;
use memory_protocol::memory::{Dispatch, DispatchReply, ADAPTER_VERSION};
impl Context {
    pub async fn dispatch(&self, r: Dispatch) -> Result<DispatchReply> {
        let compose = r.method == "POST" && r.path.ends_with("/context-pack");
        if compose && r.body.get("recall_composition").is_some() {
            return tokio::time::timeout(
                std::time::Duration::from_millis(integrated::TOTAL_MS),
                Box::pin(self.dispatch_once(r)),
            )
            .await
            .unwrap_or(Err(Error::Unavailable));
        }
        let first = Box::pin(self.dispatch_once(r.clone())).await;
        if compose
            && r.body.get("recall_composition").is_none()
            && matches!(first, Err(Error::Conflict))
        {
            Box::pin(self.dispatch_once(r)).await
        } else {
            first
        }
    }
    async fn dispatch_once(&self, r: Dispatch) -> Result<DispatchReply> {
        if r.contract_version != ADAPTER_VERSION || r.query.is_some() || r.stream_cursor.is_some() {
            return Err(Error::Invalid);
        }
        let path = r
            .path
            .strip_prefix("/api/memory/v1")
            .or_else(|| r.path.strip_prefix("/api/v1/memory"))
            .unwrap_or(&r.path);
        let generated_key = r.request_id.to_string();
        let key = r.idempotency_key.as_deref().unwrap_or(&generated_key);
        let mut kept = None;
        let body = match (r.method.as_str(), path) {
            ("GET", "/context/workspaces") => self.workspaces(&r.scope, &r.fence).await?,
            ("POST", "/context-pack") => json!(
                self.compose_kept(
                    &r.scope,
                    &r.fence,
                    key,
                    serde_json::from_value(r.body.clone())?,
                    &mut kept,
                )
                .await?
            ),
            ("POST", "/context/deliveries") => {
                let mut body = r.body.clone();
                let emitted = body
                    .as_object_mut()
                    .and_then(|b| b.remove("emitted"))
                    .map(serde_json::from_value)
                    .transpose()?;
                self.deliver_output(&r.scope, &r.fence, serde_json::from_value(body)?, emitted)
                    .await?
            }
            ("POST", "/context/task-ready-evidence") => {
                self.evidence(&r.scope, &r.fence, serde_json::from_value(r.body.clone())?)
                    .await?
            }
            ("POST", "/proactive-surface") => {
                crate::memory::proactive::surface(
                    self,
                    &r.scope,
                    &r.fence,
                    key,
                    serde_json::from_value(r.body.clone())?,
                )
                .await?
            }
            ("GET", path) if path.starts_with("/context/packs/") => {
                self.inspect(
                    &r.scope,
                    &r.fence,
                    path.trim_start_matches("/context/packs/"),
                )
                .await?
            }
            _ => return Err(Error::Unavailable),
        };
        kept::point("reply").await;
        self.finish_kept(r, body, kept).await
    }

    #[cfg(test)]
    pub(super) async fn finish_reply(&self, r: Dispatch, body: Value) -> Result<DispatchReply> {
        self.finish_kept(r, body, None).await
    }

    pub(super) async fn finish_kept(
        &self,
        r: Dispatch,
        mut body: Value,
        kept: Option<kept::Kept>,
    ) -> Result<DispatchReply> {
        let path = r
            .path
            .strip_prefix("/api/memory/v1")
            .or_else(|| r.path.strip_prefix("/api/v1/memory"))
            .unwrap_or(&r.path);
        // Reauthorize the transport reply after composition and receipt commits.
        let mut a = if r.method == "GET" && path.starts_with("/context/packs/") {
            self.store
                .access(&r.scope, &r.fence, "memory.inspect", false)
                .await?
        } else {
            self.gate(&r.scope, &r.fence).await?
        };
        if r.method == "GET" && path.starts_with("/context/packs/") {
            let (_, copy) =
                sources::load_pack(&mut a, path.trim_start_matches("/context/packs/"), true)
                    .await?;
            if copy.is_none() {
                body = json!({"pack":null,"deliveries":[],"legacy_references":[],"evidence_state":"unavailable","message":"Historical evidence is unavailable under the current policy or source state."});
            }
        }
        if let Some(pack) = body["pack_id"]
            .as_str()
            .or_else(|| body["evidence"]["pack_id"].as_str())
        {
            let mut still = None;
            if let Some(mut kept) = kept.filter(|k| k.recall.moved(&a)) {
                if self.still(&mut a, &mut kept).await? {
                    still = Some(a.snapshot);
                }
            }
            let (_, copy) = sources::load_pack_at(&mut a, pack, false, still).await?;
            if r.method == "POST" && path == "/context-pack" {
                let copy = copy.ok_or(Error::NotFound)?;
                if let Some(pending) = copy.pending_standing {
                    // Commit only after the final reply/source gate, under its
                    // policy lock. A refused response leaves fallback eligible.
                    let changed = sqlx::query("UPDATE memory_standing_sessions SET digest=$4,touched_at=clock_timestamp() WHERE binding_id=$1 AND actor_id=$2 AND session_id=$3 AND digest=$5")
                        .bind(a.scope.binding_id).bind(a.scope.actor_id).bind(pending.session_id)
                        .bind(pending.digest).bind(pending.previous)
                        .execute(&mut *a.tx).await?.rows_affected();
                    if changed != 1 {
                        return Err(Error::Conflict);
                    }
                    sqlx::query("UPDATE memory_context_packs SET payload=payload-'pending_standing' WHERE pack_id=$1 AND binding_id=$2 AND actor_id=$3")
                        .bind(pack).bind(a.scope.binding_id).bind(a.scope.actor_id)
                        .execute(&mut *a.tx).await?;
                }
                body = json!(copy.pack);
                if copy.request.automatic {
                    body["item_output"] = json!(true);
                }
            }
        }
        a.commit().await?;
        Ok(DispatchReply {
            contract_version: ADAPTER_VERSION.into(),
            request_id: r.request_id,
            scope: r.scope,
            fence: r.fence,
            status: 200,
            receipt_id: body["receipt_id"].as_str().and_then(|v| v.parse().ok()),
            body,
            retry_after_seconds: None,
            download: None,
        })
    }
}
