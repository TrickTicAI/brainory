use super::{error::Failure, store::Binding};
use memory_protocol::memory::*;
use reqwest::{Client, Url};
use serde::{de::DeserializeOwned, Serialize};
use std::time::Duration;
use time::OffsetDateTime;

pub(super) const MAX_REPLY: usize = 2 * 1024 * 1024;
pub(super) fn client(timeout: Duration) -> Result<Client, Failure> {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .timeout(timeout)
        .build()
        .map_err(|_| Failure::unavailable())
}
fn endpoint(base: &str, suffix: &str) -> Result<Url, Failure> {
    let mut url = Url::parse(base).map_err(|_| Failure::unavailable())?;
    let loopback = url
        .host_str()
        .is_some_and(|h| h == "127.0.0.1" || h == "[::1]");
    if (url.scheme() != "https" && !(url.scheme() == "http" && loopback))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
    {
        return Err(Failure::unavailable());
    }
    url.set_path(suffix);
    Ok(url)
}
async fn post<T: DeserializeOwned>(
    client: &Client,
    b: &Binding,
    credential: &str,
    path: &str,
    body: &impl Serialize,
) -> Result<T, Failure> {
    let mut response = client
        .post(endpoint(&b.base_url, path)?)
        .bearer_auth(credential)
        .json(body)
        .send()
        .await
        .map_err(|_| Failure::unavailable())?;
    if matches!(response.status().as_u16(), 404 | 405 | 426 | 501) {
        return Err(Failure::unsupported());
    }
    if matches!(response.status().as_u16(), 401 | 403) {
        return Err(Failure::denied());
    }
    if response.status() != reqwest::StatusCode::OK {
        return Err(Failure::unavailable());
    }
    if response
        .content_length()
        .is_some_and(|n| n > MAX_REPLY as u64)
    {
        return Err(Failure::upstream());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Failure::unavailable())? {
        if bytes.len() + chunk.len() > MAX_REPLY {
            return Err(Failure::upstream());
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| Failure::upstream())
}
pub(super) async fn negotiate(
    client: &Client,
    b: &Binding,
    credential: &str,
) -> Result<AuthorityCapabilities, Failure> {
    let caps: AuthorityCapabilities = post(
        client,
        b,
        credential,
        "/api/v1/memory/ade/negotiate",
        &Negotiation {
            contract_version: ADAPTER_VERSION.into(),
            scope: b.scope.clone(),
        },
    )
    .await?;
    let now = OffsetDateTime::now_utc().unix_timestamp();
    if caps.contract_version != ADAPTER_VERSION
        || (b.scope.scope_type == "business_context"
            && caps.business_context_version.as_deref() != Some(BUSINESS_CONTEXT_VERSION))
        || !caps.atomic_idempotency
        || !caps.commit_fencing
        || !caps.scoped_resources
    {
        return Err(Failure::unsupported());
    }
    if caps.scope != b.scope {
        return Err(Failure::denied());
    }
    if caps.expires_at <= now
        || caps.expires_at > now + 60
        || caps.fence.policy_epochs.is_empty()
        || caps.fence.policy_epochs.iter().any(|e| *e < 0)
        || caps.fence.permission_revision < 0
        || caps.fence.deletion_watermark < 0
    {
        return Err(Failure::unsupported());
    }
    Ok(caps)
}
pub(super) async fn dispatch(
    client: &Client,
    b: &Binding,
    credential: &str,
    request: &Dispatch,
) -> Result<DispatchReply, Failure> {
    let reply: DispatchReply = post(
        client,
        b,
        credential,
        "/api/v1/memory/ade/dispatch",
        request,
    )
    .await?;
    if reply.contract_version != ADAPTER_VERSION
        || reply.scope != request.scope
        || reply.request_id != request.request_id
        || !(200..=599).contains(&reply.status)
        || (300..=399).contains(&reply.status)
    {
        return Err(Failure::upstream());
    }
    Ok(reply)
}

pub(super) fn coverage(caps: &AuthorityCapabilities) -> bool {
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let required: std::collections::HashSet<_> = caps.required_components.iter().copied().collect();
    let observed: std::collections::HashSet<_> =
        caps.coverage.iter().map(|c| c.component_id).collect();
    caps.controls_version.as_deref() == Some(CONTROLS_VERSION)
        && caps.inventory_complete
        && !caps.required_components.is_empty()
        && required.len() == caps.required_components.len()
        && observed.len() == caps.coverage.len()
        && required == observed
        && caps.coverage.iter().all(|c| {
            c.state == CoverageState::Verified
                && c.observed_policy_epochs == caps.fence.policy_epochs
                && c.expires_at > now
                && c.expires_at <= now + 60
        })
}
