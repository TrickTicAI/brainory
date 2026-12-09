//! Closed operator-configured preparation. No ordinary memory operation is
//! admitted here, and no configuration is accepted from request JSON.
use super::*;
use crate::memory::{clients::Fleet, store::items::ServiceIdentity};
use memory_protocol::memory::integration::{self as wire, Operation};

pub(super) fn setup_route(path: &str) -> bool {
    (path.starts_with("/api/v1/hosts/")
        && path.contains("/memory-client")
        && !path.ends_with("/verify"))
        || path.starts_with("/api/memory/v1/receipts/")
}

fn identity(p: &ResolvedPrincipal) -> Result<ServiceIdentity, Failure> {
    if p.credential_class != CredentialClass::Service || p.scope.actor_kind != ActorKind::Owner {
        return Err(Failure::denied());
    }
    Ok(ServiceIdentity {
        credential_id: p.credential_id,
        grant_id: p.grant_id,
    })
}

pub(super) async fn authorize(
    a: &Authority,
    headers: &HeaderMap,
) -> Result<ResolvedPrincipal, Failure> {
    let p = a.principal_scope(headers, true).await?;
    if !p
        .scope
        .capabilities
        .iter()
        .any(|c| c == wire::CLIENT_CAPABILITY)
    {
        return Err(Failure::denied());
    }
    a.store
        .prepare_service_metadata(&p.scope, &p.fence, identity(&p)?)
        .await
        .map_err(failure)?
        .commit()
        .await
        .map_err(failure)?;
    Ok(p)
}

/// Only binding/Fence metadata for an installed scoped agent. This is not an
/// ordinary read permit and never borrows the ADE's owner/service identity.
pub(super) async fn agent_metadata(
    a: &Authority,
    headers: &HeaderMap,
) -> Result<ResolvedPrincipal, Failure> {
    let p = a.principal_scope(headers, false).await?;
    if p.credential_class != CredentialClass::Agent || p.scope.actor_kind != ActorKind::Agent {
        return Err(Failure::denied());
    }
    a.store
        .prepare_agent_metadata(&p.scope, &p.fence, p.grant_id, p.credential_id)
        .await
        .map_err(failure)?
        .commit()
        .await
        .map_err(failure)?;
    Ok(p)
}

async fn recheck(a: &Authority, headers: &HeaderMap, p: &ResolvedPrincipal) -> Result<(), Failure> {
    let current = authorize(a, headers).await?;
    if !current.same_credential(p) || current.scope != p.scope || current.fence != p.fence {
        return Err(Failure::changed());
    }
    Ok(())
}

pub(super) async fn negotiate(
    a: &Authority,
    headers: &HeaderMap,
    r: Negotiation,
) -> Result<AuthorityCapabilities, Failure> {
    let p = authorize(a, headers).await?;
    if r.contract_version != ADAPTER_VERSION || r.scope != p.scope {
        return Err(Failure::denied());
    }
    Ok(Authority::capability_metadata(p.scope, p.fence, true))
}

pub(super) async fn dispatch(
    a: &Authority,
    headers: &HeaderMap,
    r: Dispatch,
) -> Result<DispatchReply, Failure> {
    let p = authorize(a, headers).await?;
    if r.contract_version != ADAPTER_VERSION || r.scope != p.scope {
        return Err(Failure::denied());
    }
    if r.fence != p.fence {
        return Err(Failure::changed());
    }
    if !setup_route(&r.path) {
        return Err(Failure::unsupported());
    }
    let route = catalog::registry()
        .iter()
        .find(|route| {
            let mut source = (*route).clone();
            source.path = route.source.clone();
            route.method == r.method && source.actual_source(&r.path).is_some()
        })
        .ok_or_else(Failure::invalid)?;
    catalog::authorize(route, &p.scope, &r.body, Some(&p.fence))?;
    let reply = Fleet::new(a.store.clone())
        .prepare_dispatch(r, identity(&p)?)
        .await;
    recheck(a, headers, &p).await?;
    Ok(reply)
}

// A lookup is only a routing hint: the admitted Fleet operation repeats command
// binding, actor, daemon, generation and pending-state checks under its pin.
async fn command_client(
    a: &Authority,
    p: &ResolvedPrincipal,
    command: Uuid,
) -> Result<Uuid, Failure> {
    sqlx::query_scalar("SELECT client_id FROM memory_client_commands WHERE id=$1 AND binding_id=$2 AND actor_id=$3")
        .bind(command).bind(p.scope.binding_id).bind(p.scope.actor_id)
        .fetch_optional(&a.pool).await.map_err(|_| Failure::unavailable())?
        .ok_or_else(|| Failure::new(StatusCode::NOT_FOUND, "not_found"))
}

pub(super) async fn integration(
    a: &Authority,
    headers: &HeaderMap,
    r: wire::Request,
) -> Result<wire::Reply, Failure> {
    if r.contract_version != wire::VERSION || r.request_id.is_nil() {
        return Err(Failure::invalid());
    }
    let p = authorize(a, headers).await?;
    if r.scope != p.scope {
        return Err(Failure::denied());
    }
    if r.fence != p.fence {
        return Err(Failure::changed());
    }
    let (host, client) = match &r.operation {
        Operation::Enroll { host_id, .. } | Operation::Connection { host_id, .. } => {
            (Some(*host_id), None)
        }
        Operation::PendingDelivery { command_id }
        | Operation::Delivery { command_id, .. }
        | Operation::Acknowledge { command_id, .. }
        | Operation::DeliveryFailed { command_id, .. } => {
            (None, Some(command_client(a, &p, *command_id).await?))
        }
        Operation::BindWorkspace { client_id, .. }
        | Operation::ObserveAttested { client_id, .. } => (None, Some(*client_id)),
        // Attested source metadata cannot establish trusted business projection.
        Operation::EnrollBusiness { .. } => return Err(Failure::unsupported()),
    };
    let component = a
        .context
        .home_component(p.scope.binding_id, host, client)
        .map_err(|_| Failure::denied())?;
    let prepared = Fleet::new(a.store.clone())
        .prepare_client(&p.scope, &p.fence, identity(&p)?, component)
        .await
        .map_err(failure)?;
    let body = match r.operation {
        Operation::Enroll {
            host_id,
            daemon_id,
            home,
            authority_origin,
        } => {
            let id = prepared
                .enroll(crate::memory::clients::AttestedHome {
                    host: host_id,
                    daemon: daemon_id,
                    home,
                    authority_origin,
                })
                .await
                .map_err(failure)?;
            json!({"client_id":id})
        }
        Operation::Connection {
            daemon_id, online, ..
        } => {
            prepared
                .connection(daemon_id, online)
                .await
                .map_err(failure)?;
            json!({"recorded":true})
        }
        Operation::PendingDelivery { command_id } => {
            let daemon = prepared
                .pending_delivery(command_id)
                .await
                .map_err(failure)?;
            json!({"delivery":daemon.map(|daemon_id| json!({"daemon_id":daemon_id,"command_id":command_id}))})
        }
        Operation::Delivery {
            command_id,
            daemon_id,
        } => json!(prepared
            .delivery(command_id, daemon_id)
            .await
            .map_err(failure)?),
        Operation::Acknowledge {
            command_id,
            daemon_id,
            report,
        } => {
            prepared
                .acknowledge(command_id, daemon_id, report)
                .await
                .map_err(failure)?;
            json!({"recorded":true})
        }
        Operation::DeliveryFailed {
            command_id,
            daemon_id,
            reason,
        } => {
            prepared
                .delivery_failed(command_id, daemon_id, reason)
                .await
                .map_err(failure)?;
            json!({"recorded":true})
        }
        Operation::BindWorkspace {
            client_id,
            daemon_id,
            workspace,
        } => {
            let source = prepared
                .bind_workspace(client_id, daemon_id, workspace)
                .await
                .map_err(failure)?;
            json!({"source_id":source})
        }
        Operation::ObserveAttested {
            client_id,
            daemon_id,
            source_id,
            observation,
        } => {
            prepared
                .observe_workspace(client_id, daemon_id, source_id, observation)
                .await
                .map_err(failure)?;
            json!({"recorded":true})
        }
        Operation::EnrollBusiness { .. } => return Err(Failure::unsupported()),
    };
    // Source observation can advance snapshot_revision, not a policy Fence.
    // Preserve the documented admission-fence echo and reject unrelated policy,
    // credential or grant changes rather than treating them as our own result.
    recheck(a, headers, &p).await?;
    Ok(wire::Reply {
        contract_version: wire::VERSION.into(),
        request_id: r.request_id,
        scope: p.scope,
        fence: p.fence,
        body,
    })
}
