//! Scoped, private service-to-service integration. Never routed by the facade
//! catalog, so browser dispatch cannot turn caller data into host attestation.
use super::*;
use crate::memory::clients::{AttestedHome, Fleet};
use axum::extract::Path;
use memory_protocol::memory::integration::{self as wire, Operation};

async fn authorize(
    a: &Authority,
    headers: &HeaderMap,
    capability: &str,
) -> Result<ResolvedPrincipal, Failure> {
    if a.context.is_closed_preparation() {
        if capability != wire::CLIENT_CAPABILITY {
            return Err(Failure::unsupported());
        }
        return super::bootstrap::authorize(a, headers).await;
    }
    let principal = a.principal_scope(headers, true).await?;
    let (s, f) = (&principal.scope, &principal.fence);
    if s.actor_kind != ActorKind::Owner || !s.capabilities.iter().any(|c| c == capability) {
        return Err(Failure::denied());
    }
    a.store
        .access_base(s, f, "memory.manage_clients", false)
        .await
        .map_err(failure)?
        .commit()
        .await
        .map_err(failure)?;
    Ok(principal)
}

pub(super) async fn manifest(
    State(a): State<Authority>,
    headers: HeaderMap,
) -> Result<Json<wire::BundleManifest>, Failure> {
    authorize(&a, &headers, wire::CLIENT_CAPABILITY).await?;
    Ok(Json(crate::agent_bundle::manifest()))
}

pub(super) async fn bundle(
    State(a): State<Authority>,
    headers: HeaderMap,
    Path(digest): Path<String>,
) -> Result<Json<wire::Bundle>, Failure> {
    authorize(&a, &headers, wire::CLIENT_CAPABILITY).await?;
    let bundle = crate::agent_bundle::bundle();
    if digest != bundle.manifest.sha256 {
        return Err(Failure::new(StatusCode::NOT_FOUND, "bundle_not_found"));
    }
    Ok(Json(bundle))
}

pub(super) async fn dispatch(
    State(a): State<Authority>,
    headers: HeaderMap,
    Json(r): Json<wire::Request>,
) -> Result<Json<wire::Reply>, Failure> {
    if a.context.is_closed_preparation() {
        return super::bootstrap::integration(&a, &headers, r)
            .await
            .map(Json);
    }
    if r.contract_version != wire::VERSION {
        return Err(Failure::invalid());
    }
    let capability = if matches!(&r.operation, Operation::EnrollBusiness { .. }) {
        wire::BUSINESS_CAPABILITY
    } else {
        wire::CLIENT_CAPABILITY
    };
    let principal = authorize(&a, &headers, capability).await?;
    let scope = principal.scope.clone();
    let fence = principal.fence.clone();
    if r.scope != scope {
        return Err(Failure::denied());
    }
    if r.fence != fence {
        return Err(Failure::changed());
    }
    let fleet = Fleet::new(a.store.clone());
    let body = match r.operation {
        Operation::Enroll {
            host_id,
            daemon_id,
            home,
            authority_origin,
        } => {
            let configured: String = sqlx::query_scalar("SELECT base_url FROM memory_facade_authorities WHERE id=$1 AND epoch=$2 AND revoked_at IS NULL")
                .bind(scope.authority_id).bind(scope.authority_epoch).fetch_one(&a.pool).await.map_err(|_| Failure::unavailable())?;
            if authority_origin != configured {
                return Err(Failure::denied());
            }
            let id = fleet
                .enroll(
                    &scope,
                    &fence,
                    AttestedHome {
                        host: host_id,
                        daemon: daemon_id,
                        home,
                        authority_origin,
                    },
                )
                .await
                .map_err(failure)?;
            json!({"client_id":id})
        }
        Operation::Connection {
            host_id,
            daemon_id,
            online,
        } => {
            fleet
                .connection(&scope, &fence, host_id, daemon_id, online)
                .await
                .map_err(failure)?;
            json!({"recorded":true})
        }
        Operation::PendingDelivery { command_id } => {
            let daemon = fleet
                .pending_delivery(&scope, &fence, command_id)
                .await
                .map_err(failure)?;
            json!({"delivery":daemon.map(|daemon_id| json!({"daemon_id":daemon_id,"command_id":command_id}))})
        }
        Operation::Delivery {
            command_id,
            daemon_id,
        } => {
            json!(fleet
                .delivery(&scope, &fence, command_id, daemon_id)
                .await
                .map_err(failure)?)
        }
        Operation::Acknowledge {
            command_id,
            daemon_id,
            report,
        } => {
            fleet
                .acknowledge(&scope, &fence, daemon_id, command_id, report)
                .await
                .map_err(failure)?;
            json!({"recorded":true})
        }
        Operation::DeliveryFailed {
            command_id,
            daemon_id,
            reason,
        } => {
            fleet
                .delivery_failed(&scope, &fence, command_id, daemon_id, reason)
                .await
                .map_err(failure)?;
            json!({"recorded":true})
        }
        Operation::BindWorkspace {
            client_id,
            daemon_id,
            workspace,
        } => {
            let id = fleet
                .bind_workspace(&scope, &fence, client_id, daemon_id, workspace)
                .await
                .map_err(failure)?;
            json!({"source_id":id})
        }
        Operation::ObserveAttested {
            client_id,
            daemon_id,
            source_id,
            observation,
        } => {
            fleet
                .observe_workspace(&scope, &fence, client_id, daemon_id, source_id, observation)
                .await
                .map_err(failure)?;
            json!({"recorded":true})
        }
        Operation::EnrollBusiness {
            configuration,
            native_coverage,
        } => {
            configuration
                .config
                .validate()
                .map_err(|_| Failure::invalid())?;
            a.store
                .enroll_business(&scope, &fence, &configuration, &native_coverage)
                .await
                .map_err(failure)?;
            json!({"enrolled":true})
        }
    };
    // Re-resolve service credential as well as grant/fence before returning any
    // credential-bearing delivery. Revocation cannot yield successful delivery.
    let current = authorize(&a, &headers, capability).await?;
    if !current.same_credential(&principal) || current.scope != scope || current.fence != fence {
        return Err(Failure::changed());
    }
    Ok(Json(wire::Reply {
        contract_version: wire::VERSION.into(),
        request_id: r.request_id,
        scope,
        fence,
        body,
    }))
}
