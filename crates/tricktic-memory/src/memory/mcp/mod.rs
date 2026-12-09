//! Compatible tool transport over the isolated owned adapter. Eight discovery
//! contracts with receipt-bound feedback and automatic recall provenance.
use crate::memory::{
    retrieval::Retrieval,
    store::items::{Error, Result},
};
use memory_protocol::memory::{tools::*, Dispatch, DispatchReply, Mode, ADAPTER_VERSION};
use serde_json::{json, Value};
impl Retrieval {
    pub async fn dispatch_retrieval(&self, r: Dispatch) -> Result<DispatchReply> {
        if r.contract_version != ADAPTER_VERSION || r.stream_cursor.is_some() {
            return Err(Error::Invalid);
        }
        let read_only = r.path.contains("/read-only");
        let body = match (r.method.as_str(), r.path.as_str()) {
            ("POST", "/api/v1/memory/recall-events") => {
                self.event(&r.scope, &r.fence, r.body.clone()).await?
            }
            ("GET", "/api/v1/memory/mcp/tools" | "/api/v1/memory/mcp/read-only/tools") => {
                self.tools(&r, read_only).await?
            }
            ("POST", "/api/v1/memory/mcp" | "/api/v1/memory/mcp/read-only") => {
                self.rpc(&r, read_only).await?
            }
            ("POST", "/api/v1/memory/recall-preview") => {
                self.recall_for(
                    &r.scope,
                    &r.fence,
                    serde_json::from_value(r.body.clone())?,
                    false,
                    crate::memory::retrieval::Purpose::RecallTest,
                )
                .await?
            }
            ("GET", p) if p.starts_with("/api/v1/memories") => self.files(&r).await?,
            ("POST", "/api/v1/memories") => self.write_file(&r).await?,
            ("PUT", p) if p.starts_with("/api/v1/memories/") => self.write_file(&r).await?,
            _ => return Err(Error::Unavailable),
        };
        // Covers discovery, virtual files and guarded-write handoff too.
        let cap = r.scope.capabilities.first().ok_or(Error::Denied)?;
        self.store
            .access(&r.scope, &r.fence, cap, false)
            .await?
            .commit()
            .await?;
        Ok(DispatchReply {
            contract_version: ADAPTER_VERSION.into(),
            request_id: r.request_id,
            scope: r.scope,
            fence: r.fence,
            status: 200,
            receipt_id: body["receipt_id"].as_str().and_then(|s| s.parse().ok()),
            body,
            retry_after_seconds: None,
            download: None,
        })
    }
    async fn tools(&self, r: &Dispatch, readonly: bool) -> Result<Value> {
        let cap = r.scope.capabilities.first().ok_or(Error::Denied)?;
        let mut a = self.store.access(&r.scope, &r.fence, cap, false).await?;
        let legacy: bool = sqlx::query_scalar(
            "SELECT legacy_memory_v1 FROM memory_facade_grants WHERE binding_id=$1 AND actor_id=$2",
        )
        .bind(r.scope.binding_id)
        .bind(r.scope.actor_id)
        .fetch_one(&mut *a.tx)
        .await?;
        let mut list = memory_tool_list();
        list["tools"]
            .as_array_mut()
            .ok_or(Error::Invalid)?
            .retain(|t| {
                let n = t["name"].as_str().unwrap_or("");
                (r.scope.capabilities.iter().any(|c| c == n)
                    || (legacy
                        && n == "correct"
                        && r.scope.capabilities.iter().any(|c| c == "remember")))
                    && (!(readonly || r.scope.read_only) || n == "recall")
                    && (r.fence.mode != Mode::Off)
                    && (r.fence.mode != Mode::ReadOnly
                        || n == "recall"
                        || n == "memory.promotion_status")
            });
        a.commit().await?;
        Ok(list)
    }
    async fn rpc(&self, r: &Dispatch, readonly: bool) -> Result<Value> {
        if r.body["jsonrpc"] != "2.0" {
            return Ok(failure(&r.body, -32600, "invalid_request"));
        }
        let method = r.body["method"].as_str().unwrap_or("");
        let result:Result<Value>=match method {
            "initialize"=>self.tools(r,readonly).await.map(|_|json!({"protocolVersion":MEMORY_MCP_PROTOCOL_VERSION,"capabilities":{"tools":{}},"serverInfo":{"name":MEMORY_MCP_SERVER_NAME,"version":MEMORY_MCP_SERVER_VERSION}})),
            "tools/list"=>self.tools(r,readonly).await,
            "ping"=>self.tools(r,readonly).await.map(|_|json!({})),
            _=>{
                let (name,args)=if method=="tools/call"{(r.body["params"]["name"].as_str().unwrap_or(""),r.body["params"]["arguments"].clone())}else{(method,r.body["params"].clone())};
                let list=self.tools(r,readonly).await?;
                if !list["tools"].as_array().ok_or(Error::Invalid)?.iter().any(|t|t["name"]==name){return Ok(failure(&r.body,-32601,"method_not_found"));}
                if name=="recall" {
                    match serde_json::from_value::<memory_protocol::memory::retrieval::Recall>(args){
                        Ok(mut q)=>{
                            let hook=q.automatic;
                            q.chooser_excerpt = hook && method == "tools/call"
                                && r.body["params"]["_meta"]["tricktic.memory/chooser-excerpt"] == "v1";
                            self.recall(&r.scope,&r.fence,q,hook).await.map(|recall|{
                            let payload=json!({"event_id":recall["event_id"],"recall":recall});
                            if method=="tools/call"{json!({"content":[{"type":"text","text":payload.to_string()}],"structuredContent":payload})}else{payload}
                        })},
                        Err(_)=>Err(Error::Invalid),
                    }
                }else if name=="memory.mark_useful"{
                    crate::memory::feedback::Feedback::new(self.store.clone()).tool(&r.scope,&r.fence,r.idempotency_key.as_deref().unwrap_or(""),&args).await.map(|payload| if method=="tools/call"{json!({"content":[{"type":"text","text":payload.to_string()}],"structuredContent":payload})}else{payload})
                }else{
                    return match self.store.dispatch_write_tool(r).await {Ok(v)=>Ok(v),Err(e)=>Ok(error(&r.body,e))};
                }
            }
        };
        Ok(match result {
            Ok(value) => json!({"jsonrpc":"2.0","id":r.body["id"],"result":value}),
            Err(Error::NotFound)
                if r.body["params"]["name"] == "memory.mark_useful"
                    || r.body["method"] == "memory.mark_useful" =>
            {
                failure(&r.body, -32000, "memory_not_shown")
            }
            Err(e) => error(&r.body, e),
        })
    }
}
fn failure(body: &Value, code: i64, reason: &str) -> Value {
    json!({"jsonrpc":"2.0","id":body["id"],"error":{"code":code,"message":crate::memory::errors::message(reason),"data":{"code":reason,"retryable":crate::memory::errors::retryable(reason)}}})
}
fn error(body: &Value, e: Error) -> Value {
    let (code, reason) = match e {
        Error::Invalid => (-32602, "invalid_request"),
        Error::SecretProhibited => (-32000, "secret_prohibited"),
        Error::Denied => (-32000, "capability_denied"),
        Error::Conflict => (-32000, "revision_conflict"),
        Error::NotFound => (-32000, "not_found"),
        Error::Timeout => (-32000, "request_timeout"),
        Error::ProviderTimeout => (-32000, "provider_timeout"),
        Error::ProviderUnavailable => (-32000, "provider_unavailable"),
        Error::RateLimited => (-32000, "rate_limited"),
        Error::Expired => (-32000, "snapshot_expired"),
        Error::Unavailable => (-32000, "unavailable"),
        Error::Internal | Error::Incomplete => (-32603, "internal"),
    };
    failure(body, code, reason)
}

#[cfg(test)]
mod error_tests {
    use super::*;
    #[test]
    fn failures_name_the_cause_and_never_guess_configuration() {
        for (error_value, code) in [
            (Error::Timeout, "request_timeout"),
            (Error::ProviderTimeout, "provider_timeout"),
            (Error::ProviderUnavailable, "provider_unavailable"),
            (Error::RateLimited, "rate_limited"),
            (Error::Internal, "internal"),
            (Error::Unavailable, "unavailable"),
            (Error::Expired, "snapshot_expired"),
        ] {
            let response = error(&json!({"id":17}), error_value);
            assert_eq!(response["error"]["data"]["code"], code);
            assert_eq!(response["id"], 17);
            assert!(!response.to_string().contains("feature_unconfigured"));
        }
    }
}
