//! EX-38: sign-in for the pages shown inside the ADE's Memory window
//! (`tricktic.memory.embed.v1`, docs/specs/memory-embed.md).
//!
//! The ADE's server holds a service credential for this service. With it, it
//! buys a one-time ticket on the agent listener. The ADE's page hands that
//! ticket to the framed page, which spends it here for a short session in an
//! `HttpOnly` cookie limited to `/embed/`. The framed page's script never
//! holds anything that works twice, and the session never has more standing
//! than the credential that bought the ticket: it uses that actor's own owner
//! grants and creates none.
use super::{cookie_token, refusal, unavailable, Origin, Settings, Signed, Site};
use crate::memory::service::{error::Failure, Authority};
use axum::{
    extract::State,
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use memory_protocol::Uuid;
use rand::RngCore;
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

pub const EMBED_VERSION: &str = "tricktic.memory.embed.v1";
/// Long enough for the ADE to pass the ticket to the frame it just opened.
const TICKET_SECONDS: i64 = 60;
/// The framed page asks the ADE for a new ticket shortly before this runs out.
const SESSION_SECONDS: i64 = 15 * 60;
const REDEEM_ATTEMPTS_PER_MINUTE: u32 = 30;
const COOKIE: &str = "tm-embed";
const SECURE_COOKIE: &str = "__Secure-tm-embed";

fn secret() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn token_form(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::memory::service) struct TicketRequest {
    contract_version: String,
    /// The origin of the ADE page that will frame the memory pages.
    origin: String,
}

/// `POST /api/v1/memory/ade/embed-ticket` on the agent listener, for an ADE
/// service credential only. The ticket is bound to that credential's account
/// and actor and to the one page origin named here.
pub(in crate::memory::service) async fn ticket(
    State(a): State<Authority>,
    headers: HeaderMap,
    Json(request): Json<TicketRequest>,
) -> Result<Json<Value>, Failure> {
    if a.context.is_closed_preparation() {
        return Err(Failure::unsupported());
    }
    let principal = a.principal(&headers, true).await?;
    if request.contract_version != EMBED_VERSION {
        return Err(Failure::invalid());
    }
    if !principal
        .scope
        .capabilities
        .iter()
        .any(|capability| capability == "memory.inspect")
    {
        return Err(Failure::denied());
    }
    let origin = Origin::parse(&request.origin).map_err(|_| Failure::invalid())?;
    let ticket = secret();
    let unavailable = |_| Failure::unavailable();
    sqlx::query("DELETE FROM memory_settings_embed_tickets WHERE account_id=$1 AND (used_at IS NOT NULL OR expires_at<clock_timestamp())")
        .bind(principal.scope.tenant_id)
        .execute(&a.pool)
        .await
        .map_err(unavailable)?;
    let expires_at: i64 = sqlx::query_scalar(
        "INSERT INTO memory_settings_embed_tickets(id,account_id,actor_id,embed_origin,ticket_hash,expires_at) \
         VALUES($1,$2,$3,$4,$5,clock_timestamp()+make_interval(secs=>$6::double precision)) \
         RETURNING extract(epoch FROM expires_at)::bigint",
    )
    .bind(Uuid::new_v4())
    .bind(principal.scope.tenant_id)
    .bind(principal.scope.actor_id)
    .bind(&origin.text)
    .bind(crate::auth::hash_settings_secret("embed-ticket", &ticket))
    .bind(TICKET_SECONDS)
    .fetch_one(&a.pool)
    .await
    .map_err(unavailable)?;
    Ok(Json(json!({
        "contract_version": EMBED_VERSION,
        "ticket": ticket,
        "expires_at": expires_at,
        "session_seconds": SESSION_SECONDS,
    })))
}

/// The embedded session of this request, or `sign_in_required`. It ends when
/// its time is up, when the ADE address stops being allowed, when the account
/// is revoked and when its actor holds no live owner grant any more.
pub(super) async fn signed(site: &Settings, headers: &HeaderMap) -> Result<Signed, Response> {
    let required = || refusal(StatusCode::UNAUTHORIZED, "sign_in_required");
    let token = cookie_token(headers, &[SECURE_COOKIE, COOKIE]).ok_or_else(required)?;
    let origins: Vec<&str> = site
        .config
        .embed_origins
        .iter()
        .map(|origin| origin.text.as_str())
        .collect();
    let row: Option<(Uuid, Uuid, String, i64)> = sqlx::query_as(
        "SELECT s.account_id,s.actor_id,a.upstream_owner_id,extract(epoch FROM s.expires_at)::bigint \
         FROM memory_settings_embed_sessions s JOIN memory_facade_accounts a ON a.id=s.account_id \
         WHERE s.token_hash=$1 AND s.revoked_at IS NULL AND s.expires_at>clock_timestamp() \
         AND a.revoked_at IS NULL AND s.embed_origin=ANY($2) \
         AND EXISTS(SELECT 1 FROM memory_facade_grants g JOIN memory_facade_bindings b ON b.id=g.binding_id \
         WHERE b.account_id=s.account_id AND b.revoked_at IS NULL AND g.actor_id=s.actor_id \
         AND g.actor_kind='owner' AND g.revoked_at IS NULL AND g.expires_at>clock_timestamp() \
         AND security_authority_current(g.security_generation))",
    )
    .bind(crate::auth::hash_settings_secret("embed-session", token))
    .bind(&origins)
    .fetch_optional(&site.pool)
    .await
    .map_err(|_| unavailable())?;
    let (account_id, actor, owner, expires_at) = row.ok_or_else(required)?;
    Ok(Signed {
        account_id,
        owner,
        expires_at,
        actor: Some(actor),
    })
}

fn cookie(address: Site, token: &str, seconds: i64) -> Option<HeaderValue> {
    // Over HTTPS the frame may sit in a page of another site, which needs a
    // cookie marked for that and kept apart per embedding site. On a plain
    // loopback address both pages are the same site and the strict form works.
    let value = if address.secure {
        format!("{SECURE_COOKIE}={token}; Path=/embed/; HttpOnly; Secure; SameSite=None; Partitioned; Max-Age={seconds}")
    } else {
        format!("{COOKIE}={token}; Path=/embed/; HttpOnly; SameSite=Strict; Max-Age={seconds}")
    };
    HeaderValue::from_str(&value).ok()
}

async fn view(site: &Settings, signed: &Signed) -> Result<Value, Response> {
    Ok(json!({
        "signed_in": true,
        "embedded": true,
        "account_id": signed.account_id,
        "owner": signed.owner,
        "expires_at": signed.expires_at,
        "manage_models": site.models_grant(signed).await?.is_some(),
    }))
}

/// `GET /embed/api/settings/v1/session`. Never a refusal.
pub(super) async fn session(
    State(site): State<Settings>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    match signed(&site, &headers).await {
        Ok(signed) => Ok(Json(view(&site, &signed).await?).into_response()),
        Err(_) => Ok(Json(json!({"signed_in": false, "embedded": true})).into_response()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Redeem {
    ticket: String,
    /// The origin of the page that handed the ticket over, as the browser
    /// reported it to the framed page.
    parent_origin: String,
}

/// `POST /embed/api/settings/v1/embed/session`: spends a ticket. Every
/// refusal looks the same, and a ticket shown from the wrong page is spent.
pub(super) async fn redeem(
    State(site): State<Settings>,
    Extension(address): Extension<Site>,
    headers: HeaderMap,
    Json(body): Json<Redeem>,
) -> Result<Response, Response> {
    let refused = || refusal(StatusCode::FORBIDDEN, "embed_refused");
    {
        let mut window = site
            .embed_attempts
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if window.0.elapsed() >= Duration::from_secs(60) {
            *window = (Instant::now(), 0);
        }
        window.1 += 1;
        if window.1 > REDEEM_ATTEMPTS_PER_MINUTE {
            let mut response = refusal(StatusCode::TOO_MANY_REQUESTS, "too_many_attempts");
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(60));
            return Err(response);
        }
    }
    if !token_form(&body.ticket) {
        return Err(refused());
    }
    let mut tx = site.pool.begin().await.map_err(|_| unavailable())?;
    let spent: Option<(Uuid, Uuid, String, String)> = sqlx::query_as(
        "UPDATE memory_settings_embed_tickets t SET used_at=clock_timestamp() FROM memory_facade_accounts a \
         WHERE t.ticket_hash=$1 AND t.used_at IS NULL AND t.expires_at>clock_timestamp() \
         AND a.id=t.account_id AND a.revoked_at IS NULL \
         RETURNING t.account_id,t.actor_id,t.embed_origin,a.upstream_owner_id",
    )
    .bind(crate::auth::hash_settings_secret(
        "embed-ticket",
        &body.ticket.to_ascii_lowercase(),
    ))
    .fetch_optional(&mut *tx)
    .await
    .map_err(|_| unavailable())?;
    let allowed = spent.as_ref().is_some_and(|(_, _, origin, _)| {
        *origin == body.parent_origin
            && site
                .config
                .embed_origins
                .iter()
                .any(|allowed| allowed.text == *origin)
    });
    if !allowed {
        // Keep the ticket spent: shown to the wrong page, it is no longer a secret.
        tx.commit().await.map_err(|_| unavailable())?;
        return Err(refused());
    }
    let (account_id, actor, origin, owner) = spent.ok_or_else(refused)?;
    // A renewal replaces the session this frame already had.
    if let Some(previous) = cookie_token(&headers, &[SECURE_COOKIE, COOKIE]) {
        sqlx::query("UPDATE memory_settings_embed_sessions SET revoked_at=clock_timestamp() WHERE token_hash=$1 AND revoked_at IS NULL")
            .bind(crate::auth::hash_settings_secret("embed-session", previous))
            .execute(&mut *tx)
            .await
            .map_err(|_| unavailable())?;
    }
    sqlx::query("DELETE FROM memory_settings_embed_sessions WHERE account_id=$1 AND (revoked_at IS NOT NULL OR expires_at<clock_timestamp())")
        .bind(account_id)
        .execute(&mut *tx)
        .await
        .map_err(|_| unavailable())?;
    let token = secret();
    let expires_at: i64 = sqlx::query_scalar(
        "INSERT INTO memory_settings_embed_sessions(id,account_id,actor_id,embed_origin,token_hash,expires_at) \
         VALUES($1,$2,$3,$4,$5,clock_timestamp()+make_interval(secs=>$6::double precision)) \
         RETURNING extract(epoch FROM expires_at)::bigint",
    )
    .bind(Uuid::new_v4())
    .bind(account_id)
    .bind(actor)
    .bind(&origin)
    .bind(crate::auth::hash_settings_secret("embed-session", &token))
    .bind(SESSION_SECONDS)
    .fetch_one(&mut *tx)
    .await
    .map_err(|_| unavailable())?;
    tx.commit().await.map_err(|_| unavailable())?;
    let signed = Signed {
        account_id,
        owner,
        expires_at,
        actor: Some(actor),
    };
    let mut response = Json(view(&site, &signed).await?).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        cookie(address, &token, SESSION_SECONDS).ok_or_else(unavailable)?,
    );
    Ok(response)
}

/// `POST /embed/api/settings/v1/sign-out`: ends this frame's session.
pub(super) async fn sign_out(
    State(site): State<Settings>,
    Extension(address): Extension<Site>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    if let Some(token) = cookie_token(&headers, &[SECURE_COOKIE, COOKIE]) {
        sqlx::query("UPDATE memory_settings_embed_sessions SET revoked_at=clock_timestamp() WHERE token_hash=$1 AND revoked_at IS NULL")
            .bind(crate::auth::hash_settings_secret("embed-session", token))
            .execute(&site.pool)
            .await
            .map_err(|_| unavailable())?;
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        cookie(address, "", 0).ok_or_else(unavailable)?,
    );
    Ok(response)
}
