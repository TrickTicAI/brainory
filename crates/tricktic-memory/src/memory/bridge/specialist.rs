//! Specialist composition over the existing singular memory authority.
//! No endpoint, credential material or scope is accepted from a workload payload.
use super::{catalog, credentials, identity::Principal, store, transport};
use crate::AppState;
use async_trait::async_trait;
use memory_protocol::{memory::*, specialists::systems::*, Uuid};
use serde_json::Value;
use std::{path::PathBuf, time::Duration};

#[cfg(test)]
mod tests;

/// Revalidates the workload, approval digest and system authority before I/O.
#[async_trait]
pub(crate) trait Guard: Send + Sync {
    async fn recheck(&self) -> Result<(), ()>;
}

pub(crate) struct Session {
    app: AppState,
    principal: Principal,
    binding: store::Binding,
    credentials: PathBuf,
    context: Uuid,
}
impl Session {
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn load(
        app: &AppState,
        user: Uuid,
        customer: Option<Uuid>,
        operator: Uuid,
        context: Uuid,
        source: &SystemConnectionSource,
        reference: &SystemCredentialReference,
    ) -> Result<Self, ()> {
        let generation = match app.security.check().await {
            crate::security::GateStatus::Open { generation } => generation,
            _ => return Err(()),
        };
        let SystemConnectionSource::Memory { binding_id } = source else {
            return Err(());
        };
        let SystemCredentialSource::MemoryGrant {
            binding_id: credential_binding,
            grant_id,
            credential_id,
            authority_epoch,
        } = &reference.source
        else {
            return Err(());
        };
        if credential_binding != binding_id
            || reference.purpose != CredentialPurpose::BusinessSystem
        {
            return Err(());
        }
        let principal = Principal {
            user,
            customer,
            actor: operator,
            kind: ActorKind::Owner,
            token_hash: None,
            generation,
        };
        let binding = store::load(&app.db, &principal, *binding_id)
            .await
            .map_err(|_| ())?;
        if binding.grant_id != *grant_id
            || binding.credential_id != *credential_id
            || binding.scope.grant_revision != reference.generation
            || binding.scope.authority_epoch != *authority_epoch
            || binding.scope.scope_type != "business_context"
            || binding.scope.repository_id.is_some()
            || binding.scope.upstream_project_id != context.to_string()
        {
            return Err(());
        }
        let scoped: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_facade_bindings WHERE id=$1 AND business_context_id=$2 AND revoked_at IS NULL)")
            .bind(binding_id).bind(context).fetch_one(&app.db).await.map_err(|_| ())?;
        if !scoped {
            return Err(());
        }
        Ok(Self {
            app: app.clone(),
            context,
            principal,
            binding,
            credentials: PathBuf::from("/var/lib/remote-session/memory-credentials"),
        })
    }
    async fn recheck(&self) -> Result<(), ()> {
        if !matches!(self.app.security.check().await,
            crate::security::GateStatus::Open { generation } if generation == self.principal.generation)
        {
            return Err(());
        }
        let live = store::load(&self.app.db, &self.principal, self.binding.scope.binding_id)
            .await
            .map_err(|_| ())?;
        if live.scope != self.binding.scope
            || live.base_url != self.binding.base_url
            || live.credential_id != self.binding.credential_id
            || live.grant_id != self.binding.grant_id
        {
            return Err(());
        }
        let scoped: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_facade_bindings WHERE id=$1 AND business_context_id=$2 AND revoked_at IS NULL)")
            .bind(self.binding.scope.binding_id).bind(self.context).fetch_one(&self.app.db).await.map_err(|_| ())?;
        if !scoped {
            return Err(());
        }
        // Re-run the protected file checks; mere path existence is insufficient.
        credentials::load(&self.credentials, live.credential_id).map_err(|_| ())?;
        Ok(())
    }
    pub(crate) async fn verify_read(&self, guard: &dyn Guard, fence: &Fence) -> Result<(), ()> {
        let credential =
            credentials::load(&self.credentials, self.binding.credential_id).map_err(|_| ())?;
        let client = transport::client(Duration::from_secs(15)).map_err(|_| ())?;
        tokio::time::timeout(Duration::from_secs(15), async {
            guard.recheck().await?;
            self.recheck().await?;
            let current = transport::negotiate(&client, &self.binding, &credential.0)
                .await
                .map_err(|_| ())?;
            if current.fence != *fence
                || !negotiated(&current, &self.binding, "POST /api/v1/memory/mcp")
            {
                return Err(());
            }
            self.recheck().await?;
            guard.recheck().await
        })
        .await
        .map_err(|_| ())?
    }
    pub(crate) async fn probe(&self, guard: &dyn Guard, payload: &Value) -> Result<(), ()> {
        let credential =
            credentials::load(&self.credentials, self.binding.credential_id).map_err(|_| ())?;
        let client = transport::client(Duration::from_secs(15)).map_err(|_| ())?;
        tokio::time::timeout(Duration::from_secs(15), async {
            guard.recheck().await?;
            self.recheck().await?;
            let route = catalog::registry()
                .iter()
                .find(|r| r.path == "/mcp" && r.method == "POST")
                .ok_or(())?;
            catalog::authorize(route, &self.binding.scope, payload, None).map_err(|_| ())?;
            scoped_payload(&self.binding.scope, payload)?;
            let caps = transport::negotiate(&client, &self.binding, &credential.0)
                .await
                .map_err(|_| ())?;
            if !negotiated(&caps, &self.binding, &route.operation()) {
                return Err(());
            }
            catalog::authorize(route, &self.binding.scope, payload, Some(&caps.fence))
                .map_err(|_| ())?;
            self.recheck().await?;
            guard.recheck().await
        })
        .await
        .map_err(|_| ())?
    }
    pub(crate) async fn call(&self, guard: &dyn Guard, request: Call<'_>) -> Result<Reply, ()> {
        let credential =
            credentials::load(&self.credentials, self.binding.credential_id).map_err(|_| ())?;
        let client = transport::client(Duration::from_secs(15)).map_err(|_| ())?;
        let wire = Wire {
            session: self,
            guard,
            client,
            credential,
        };
        tokio::time::timeout(
            Duration::from_secs(15),
            execute(&wire, &self.binding, request),
        )
        .await
        .map_err(|_| ())?
    }
}
pub(crate) struct Call<'a> {
    pub tool: &'a str,
    pub payload: &'a Value,
    pub source_revision: Option<&'a str>,
    pub idempotency_key: &'a str,
    pub request_id: Uuid,
}
pub(crate) struct Reply {
    pub receipt_id: Option<Uuid>,
    pub mutation: bool,
    pub result: Option<Value>,
    pub fence: Fence,
}
#[async_trait]
trait Boundary: Sync {
    async fn before(&self) -> Result<(), ()>;
    async fn after(&self) -> Result<(), ()>;
    async fn negotiate(&self) -> Result<AuthorityCapabilities, ()>;
    async fn dispatch(&self, request: &Dispatch) -> Result<DispatchReply, ()>;
}
struct Wire<'a> {
    session: &'a Session,
    guard: &'a dyn Guard,
    client: reqwest::Client,
    credential: credentials::Material,
}
#[async_trait]
impl Boundary for Wire<'_> {
    async fn before(&self) -> Result<(), ()> {
        self.guard.recheck().await?;
        self.session.recheck().await
    }
    async fn after(&self) -> Result<(), ()> {
        self.session.recheck().await
    }
    async fn negotiate(&self) -> Result<AuthorityCapabilities, ()> {
        transport::negotiate(&self.client, &self.session.binding, &self.credential.0)
            .await
            .map_err(|_| ())
    }
    async fn dispatch(&self, r: &Dispatch) -> Result<DispatchReply, ()> {
        transport::dispatch(&self.client, &self.session.binding, &self.credential.0, r)
            .await
            .map_err(|_| ())
    }
}
fn negotiated(caps: &AuthorityCapabilities, b: &store::Binding, operation: &str) -> bool {
    caps.scope == b.scope
        && caps.contract_version == ADAPTER_VERSION
        && caps.expires_at > time::OffsetDateTime::now_utc().unix_timestamp()
        && caps.business_context_version.as_deref() == Some(BUSINESS_CONTEXT_VERSION)
        && caps.operations.iter().any(|o| o == operation)
        && caps.atomic_idempotency
        && caps.commit_fencing
        && caps.scoped_resources
}
fn scoped_payload(scope: &Scope, payload: &Value) -> Result<(), ()> {
    // The MCP nested scope is not one of the legacy facade selector fields.
    let args = &payload["params"]["arguments"];
    for selector in args.get("scope").into_iter().chain(
        args.get("scopes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten(),
    ) {
        if selector["type"] != scope.scope_type || selector["id"] != scope.upstream_project_id {
            return Err(());
        }
    }
    Ok(())
}
async fn execute(wire: &dyn Boundary, b: &store::Binding, call: Call<'_>) -> Result<Reply, ()> {
    let route = catalog::registry()
        .iter()
        .find(|r| r.path == "/mcp" && r.method == "POST")
        .ok_or(())?;
    if super::mcp::tool(call.payload) != Some(call.tool) {
        return Err(());
    }
    catalog::authorize(route, &b.scope, call.payload, None).map_err(|_| ())?;
    scoped_payload(&b.scope, call.payload)?;
    wire.before().await?;
    let caps = wire.negotiate().await?;
    if !negotiated(&caps, b, &route.operation()) {
        return Err(());
    }
    catalog::authorize(route, &b.scope, call.payload, Some(&caps.fence)).map_err(|_| ())?;
    let mutation = route.effect(call.payload);
    let request = Dispatch {
        contract_version: ADAPTER_VERSION.into(),
        request_id: call.request_id,
        scope: b.scope.clone(),
        fence: caps.fence.clone(),
        method: route.method.clone(),
        path: route.source.clone(),
        query: None,
        body: call.payload.clone(),
        idempotency_key: mutation.then(|| call.idempotency_key.into()),
        expected_revision: call.source_revision.map(str::to_owned),
        stream_cursor: None,
    };
    wire.before().await?;
    let reply = wire.dispatch(&request).await?;
    wire.after().await?;
    let current = wire.negotiate().await?;
    wire.after().await?;
    if !negotiated(&current, b, &route.operation())
        || current.fence != caps.fence
        || reply.fence != current.fence
        || reply.scope != request.scope
        || reply.request_id != request.request_id
        || reply.contract_version != ADAPTER_VERSION
        || !(200..300).contains(&reply.status)
        || reply.download.is_some()
        || (mutation && reply.receipt_id.is_none())
        || reply.body["jsonrpc"] != "2.0"
        || reply.body.get("id") != request.body.get("id")
        || reply.body.get("error").is_some()
        || reply.body.get("result").is_none()
        || reply
            .body
            .pointer("/result/isError")
            .and_then(Value::as_bool)
            == Some(true)
    {
        return Err(());
    }
    catalog::authorize(route, &b.scope, call.payload, Some(&current.fence)).map_err(|_| ())?;
    // Read content is bounded and returned separately from durable effect evidence.
    let result = if mutation {
        None
    } else {
        wire.before().await?;
        let value = reply
            .body
            .pointer("/result/structuredContent")
            .filter(|v| v.is_object())
            .ok_or(())?;
        if serde_json::to_vec(value).map_err(|_| ())?.len() > 64 * 1024 {
            return Err(());
        }
        Some(value.clone())
    };
    Ok(Reply {
        receipt_id: reply.receipt_id,
        mutation,
        result,
        fence: current.fence,
    })
}
