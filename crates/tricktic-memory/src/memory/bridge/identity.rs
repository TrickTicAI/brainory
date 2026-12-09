use super::error::Failure;
use crate::{auth, broker, routes::hosted_deletion, services, AppState};
use axum::http::{header, HeaderMap, StatusCode};
use memory_protocol::{memory::ActorKind, Uuid};
use std::net::SocketAddr;

#[derive(Clone)]
pub(super) struct Principal {
    pub user: Uuid,
    pub customer: Option<Uuid>,
    pub actor: Uuid,
    pub kind: ActorKind,
    pub token_hash: Option<String>,
    pub generation: i64,
}
pub(super) async fn authenticate(
    state: &AppState,
    headers: &HeaderMap,
    peer: SocketAddr,
) -> Result<Principal, Failure> {
    let token = auth::bearer_token(
        headers
            .get(header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok()),
    )
    .ok_or_else(|| Failure::new(StatusCode::UNAUTHORIZED, "unauthenticated"))?;
    let generation = match state.security.check().await {
        crate::security::GateStatus::Open { generation } => generation,
        _ => return Err(Failure::denied()),
    };
    if token.starts_with("rsm_") {
        let hash = auth::hash_secret(token);
        let row:Option<(Uuid,Option<Uuid>,Uuid)>=sqlx::query_as("SELECT a.user_id,a.customer_id,g.actor_id FROM memory_facade_grants g JOIN memory_facade_bindings b ON b.id=g.binding_id JOIN memory_facade_accounts a ON a.id=b.account_id WHERE g.token_hash=$1 AND g.actor_kind='agent' AND g.revoked_at IS NULL AND g.expires_at>clock_timestamp() AND g.security_generation=$2 AND b.revoked_at IS NULL AND a.revoked_at IS NULL")
            .bind(&hash).bind(generation).fetch_optional(&state.db).await.map_err(|_|Failure::unavailable())?;
        let (user, customer, actor) = row.ok_or_else(Failure::denied)?;
        let tenant = hosted_deletion::tenant_gate_for_user(state, user)
            .await
            .map_err(|_| Failure::denied())?;
        if tenant.map(|t| t.customer_id.0) != customer {
            return Err(Failure::denied());
        }
        return Ok(Principal {
            user,
            customer,
            actor,
            kind: ActorKind::Agent,
            token_hash: Some(hash),
            generation,
        });
    }
    let (user, customer, actor) = if token.starts_with("rso_") || token.starts_with("rha_") {
        let p = broker::authorize_tenant_request(state, headers, "/api/memory/v1", peer, None)
            .await
            .map_err(|_| Failure::denied())?;
        let tenant = hosted_deletion::tenant_gate_for_operator(state, p.operator_id, p.user_id)
            .await
            .map_err(|_| Failure::denied())?;
        (p.user_id, tenant.map(|t| t.customer_id.0), p.device_id)
    } else {
        let p = services::authenticate_android(&state.db, token)
            .await
            .map_err(|_| Failure::denied())?;
        let tenant = hosted_deletion::tenant_gate_for_user(state, p.user_id)
            .await
            .map_err(|_| Failure::denied())?;
        (p.user_id, tenant.map(|t| t.customer_id.0), p.client_id)
    };
    Ok(Principal {
        user,
        customer,
        actor,
        kind: ActorKind::Owner,
        token_hash: None,
        generation,
    })
}
