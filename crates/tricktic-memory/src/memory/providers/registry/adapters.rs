//! Transport extension ports. Only explicitly registered adapters can egress.
//! Future embedding/rerank/generation leaves implement this bounded contract.
use super::super::credentials::Material;
use super::*;
use crate::memory::ports::Permit;
use std::{net::IpAddr, time::Duration};
pub mod embedding;
pub mod generation;
pub mod rerank;

pub(super) fn validate_request(surface: Surface, input: &Value) -> Result<()> {
    if surface == Surface::QueryExpansion {
        return generation::expansion_request(input);
    }
    match capability(surface) {
        Capability::Embedding => embedding::request(input),
        Capability::Rerank => rerank::request(input),
        Capability::StructuredGeneration => generation::request(input),
    }
}
pub(super) fn validate_reply(
    surface: Surface,
    model: &Model,
    input: &Value,
    output: &Value,
) -> Result<()> {
    if surface == Surface::QueryExpansion {
        return generation::expansion_response(output);
    }
    match model.capability {
        Capability::Embedding => embedding::response(model, input, output),
        Capability::Rerank => rerank::response(input, output),
        Capability::StructuredGeneration => generation::response(input, output),
    }
}
#[cfg(test)]
pub(super) fn setup(capability: Capability) -> Value {
    match capability {
        Capability::Embedding => {
            json!({"texts":["Synthetic memory connection check."],"purpose":"document","dimensions":2})
        }
        Capability::Rerank => {
            json!({"query":"Synthetic connection check","documents":[{"id":"setup","text":"Synthetic memory connection check."}]})
        }
        Capability::StructuredGeneration => crate::memory::providers::generation::synthetic(
            memory_protocol::memory::providers::generation::Mode::Distill,
        ),
    }
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct CatalogEntry {
    pub model: String,
    pub revision: String,
    pub catalog_revision: String,
    pub capability: Capability,
    pub endpoints: Vec<Endpoint>,
    pub allowed_parameters: Vec<String>,
}
#[derive(Clone, Debug, serde::Serialize)]
pub struct Endpoint {
    pub url: String,
    pub region: String,
    pub placement: Placement,
}
/// Provider-reported quantities, kept separately from dollar cost. Only numeric
/// fields cross the transport boundary. Missing usage stays unknown.
#[derive(Debug, serde::Deserialize, serde::Serialize)]
pub struct BilledTokens {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_creation_input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_creation: Option<CacheCreation>,
}

#[derive(Debug, serde::Deserialize, serde::Serialize)]
pub struct CacheCreation {
    pub ephemeral_5m_input_tokens: u64,
    pub ephemeral_1h_input_tokens: u64,
}

pub struct Reply {
    pub billed_tokens: Option<BilledTokens>,
    pub value: Value,
    pub observed_model: String,
    pub observed_revision: String,
    pub cost: Cost,
}
#[derive(Clone, Copy, Debug)]
pub enum Failure {
    /// Confirmed no provider execution/billing. Only this state permits retry.
    NotSent,
    Credentials,
    Quota,
    Unavailable,
    /// A sent request with no authoritative result is NEVER automatically retried.
    Unknown,
    /// A sent request whose transport reported why it failed. Never retried
    /// within the call; recorded on the usage receipt.
    Reported(Report),
}
/// What a reported failure amounts to for the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    Timeout,
    Credentials,
    Quota,
    Unavailable,
    /// The model answered, but never in the required shape.
    InvalidOutput,
    /// The request itself cannot succeed as sent.
    Rejected,
    Unknown,
}
/// Content-free: every field is drawn from a fixed vocabulary or is a number,
/// never provider text, prompts, evidence or credentials.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Report {
    pub class: Class,
    /// The transport's own result category, or `unparseable`.
    pub subtype: &'static str,
    pub terminal_reason: Option<&'static str>,
    /// The typed API error kind and HTTP status, when the turn ended on one.
    pub api_error: Option<&'static str>,
    pub api_status: Option<u16>,
    /// A local validation failure or fixed-vocabulary transport diagnostic.
    /// Diagnostic tags do not change the failure class or authorize a retry.
    pub check: Option<&'static str>,
    /// Provider reset as UTC Unix seconds, never provider text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_at: Option<i64>,
}
#[async_trait::async_trait]
pub trait Adapter: Send + Sync {
    fn catalog(&self) -> Vec<CatalogEntry>;
    fn generation_modes(
        &self,
        _: &Model,
    ) -> Vec<memory_protocol::memory::providers::generation::Mode> {
        vec![]
    }
    fn generation_retention(
        &self,
        _: &Model,
    ) -> Option<memory_protocol::memory::providers::generation::Retention> {
        None
    }
    /// Whether an assignment may name this model. By default it must be in
    /// the catalog. An adapter whose catalog is a connected account's live
    /// list may accept more, so an applied model does not stop when that list
    /// is not held; such a model still has to pass its live test first.
    fn offers(&self, m: &Model) -> bool {
        self.catalog().iter().any(|e| {
            e.model == m.model
                && e.revision == m.model_revision
                && e.catalog_revision == m.catalog_revision
                && e.capability == m.capability
                && m.parameters
                    .keys()
                    .all(|k| e.allowed_parameters.contains(k))
                && e.endpoints.iter().any(|p| {
                    p.url == m.endpoint && p.region == m.region && p.placement == m.placement
                })
        })
    }
    /// Synthetic content only, using this exact model's native dimensions and
    /// supported schema. Never derive a setup probe from owner memory.
    fn synthetic_probe(&self, model: &Model) -> Value;
    /// Whether this adapter can send this request for this model: the model
    /// is its own and the request is within its size bounds. No price is
    /// involved; a call is never refused for lacking one (ADR 0005).
    fn sends(&self, model: &Model, input: &Value) -> bool;
    /// What one attempt costs at most in micro-USD at the provider's own
    /// listed price, for a preview. `None` when no price is known. It admits
    /// and refuses nothing.
    fn estimate(&self, _: &Model, _: &Value) -> Option<u64> {
        None
    }
    /// Calls billed by a flat subscription rather than per use: the usage
    /// page counts them and shows no cost.
    fn flat_rate(&self, _: &Model) -> bool {
        false
    }
    /// The account credential this model's calls use, named by the vendor
    /// account that issued it (one key per account and provider, EX-17).
    /// `None` means the model needs no key.
    fn credential(&self, _: &Model) -> Option<&'static str> {
        None
    }
    /// The provider list (`catalog::Source`) this adapter's models and prices
    /// come from when they are the connected account's live list rather than a
    /// list shipped with the release (EX-32). `None` means shipped.
    fn listing(&self) -> Option<&'static str> {
        None
    }
    /// A model identity standing for `provider`'s cheap key check in egress
    /// policy, when this adapter offers one. `None` means a key can only be
    /// proven by a model call.
    fn key_check(&self, _provider: &str) -> Option<Model> {
        None
    }
    /// One free authenticated request that sends the key and nothing else.
    /// It proves the vendor accepts the key, not that a model works.
    async fn check_key(&self, _: &Model, _: &Material) -> std::result::Result<(), Failure> {
        Err(Failure::Unavailable)
    }
    /// The credential is a login the transport itself renews and rewrites in
    /// custody. A call must not hold the row against that rewrite.
    fn renews_credential(&self, _: &Model) -> bool {
        false
    }
    async fn call(
        &self,
        permit: &Permit<'_>,
        model: &Model,
        credential: Option<&Material>,
        input: &Value,
    ) -> std::result::Result<Reply, Failure>;
}
impl Material {
    /// For the registered transport's Authorization header only; never logging.
    pub fn header(&self) -> Result<reqwest::header::HeaderValue> {
        let mut value =
            reqwest::header::HeaderValue::from_bytes(&self.0).map_err(|_| Error::Invalid)?;
        value.set_sensitive(true);
        Ok(value)
    }
}
/// Exact endpoint allowlists have no credentials, query, fragment or redirect.
pub fn endpoint(value: &str, placement: Placement) -> Result<reqwest::Url> {
    let u = reqwest::Url::parse(value).map_err(|_| Error::Invalid)?;
    if u.as_str() != value
        || !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
        || u.host_str().is_none()
        || u.port_or_known_default().is_none()
    {
        return Err(Error::Invalid);
    }
    if u.scheme() != "https" && !(u.scheme() == "http" && placement != Placement::Cloud) {
        return Err(Error::Denied);
    }
    if u.host_str()
        .is_some_and(|h| h.eq_ignore_ascii_case("localhost"))
        && placement == Placement::Cloud
    {
        return Err(Error::Denied);
    }
    Ok(u)
}
fn allowed_ip(ip: IpAddr, placement: Placement) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let b = v.octets();
            if b[0] == 0 || b[0] >= 224 || v.is_link_local() || v.is_broadcast() {
                return false;
            }
            let private = v.is_private() || v.is_loopback();
            let reserved = v.is_documentation()
                || (b[0] == 100 && (64..=127).contains(&b[1]))
                || (b[0] == 198 && (18..=19).contains(&b[1]))
                || (b[0] == 192 && b[1] == 0 && b[2] == 0);
            !reserved && (!private || placement != Placement::Cloud)
        }
        IpAddr::V6(v) => {
            if let Some(v4) = v.to_ipv4_mapped() {
                return allowed_ip(IpAddr::V4(v4), placement);
            }
            let b = v.segments();
            let local = v.is_loopback() || v.is_unique_local();
            let global = (b[0] & 0xe000) == 0x2000
                && !(b[0] == 0x2001 && (b[1] < 0x200 || b[1] == 0xdb8))
                && b[0] != 0x2002
                && !(b[0] == 0x3fff && (b[1] & 0xf000) == 0);
            global || (placement != Placement::Cloud && local)
        }
    }
}
/// A non-success HTTP status as a recorded failure: the status and a fixed
/// class, never the provider's body.
pub fn http_status(status: u16) -> Failure {
    let class = match status {
        401 | 403 => Class::Credentials,
        402 | 429 => Class::Quota,
        400 | 404 | 413 | 422 => Class::Rejected,
        500..=599 => Class::Unavailable,
        _ => Class::Unknown,
    };
    Failure::Reported(Report {
        class,
        subtype: "http_error",
        terminal_reason: None,
        api_error: None,
        api_status: Some(status),
        check: None,
        reset_at: None,
    })
}
/// Fixed diagnostics for search transports, with no URL or upstream body.
pub fn transport_failure(error: &reqwest::Error) -> Failure {
    if error.is_connect() && !error.is_timeout() {
        return Failure::NotSent;
    }
    reported(
        if error.is_timeout() {
            Class::Timeout
        } else {
            Class::Unavailable
        },
        if error.is_timeout() {
            "transport_timeout"
        } else if error.is_body() {
            "response_body"
        } else {
            "transport"
        },
    )
}
pub fn reported(class: Class, subtype: &'static str) -> Failure {
    Failure::Reported(Report {
        class,
        subtype,
        terminal_reason: None,
        api_error: None,
        api_status: None,
        check: None,
        reset_at: None,
    })
}
/// Why a call failed, from its error, for a receipt the adapter did not
/// report on. Fixed vocabulary only; cancellation stays separately classified.
pub fn failure_of(e: &Error, limit_ms: u64) -> Option<Value> {
    let class = match e {
        Error::Timeout => return Some(json!({"class":"timeout","limit_ms":limit_ms})),
        Error::Cancelled => "cancelled",
        Error::Busy => "busy",
        Error::Denied => "policy_denied",
        Error::Conflict => "configuration_changed",
        Error::NotFound => "credentials",
        Error::Quota => "quota",
        Error::Unavailable => "unavailable",
        Error::Response => "invalid_output",
        Error::Invalid => "rejected",
        _ => "unknown",
    };
    Some(json!({"class":class}))
}
/// How long a recall client is used before the endpoint is resolved and
/// checked again. EX-187: when it still resolves to the same addresses, the
/// client and its open connections are kept, so a lookup does not pay a new
/// connection every minute; changed addresses get a new, checked client.
const CLIENT_REUSE: Duration = Duration::from_secs(60);
type Pinned = (String, Placement);
type Resolved = Vec<std::net::SocketAddr>;
type Held = (Pinned, std::time::Instant, Resolved, reqwest::Client);
static RECALL_CLIENTS: std::sync::LazyLock<std::sync::Mutex<Vec<Held>>> =
    std::sync::LazyLock::new(Default::default);
/// The pinned client for embedding and rerank calls, reused so recall keeps
/// its connection instead of a new TLS handshake per call.
pub async fn recall_client(model: &Model) -> Result<reqwest::Client> {
    let key = (model.endpoint.clone(), model.placement);
    let held = {
        let clients = RECALL_CLIENTS.lock().unwrap();
        clients
            .iter()
            .find(|(k, _, _, _)| *k == key)
            .map(|(_, at, addresses, client)| (*at, addresses.clone(), client.clone()))
    };
    if let Some((_, _, client)) = held
        .as_ref()
        .filter(|(at, _, _)| at.elapsed() < CLIENT_REUSE)
    {
        return Ok(client.clone());
    }
    let (url, addresses) = resolve(&model.endpoint, model.placement).await?;
    let client = match held {
        Some((_, previous, client)) if previous == addresses => client,
        _ => build(
            &url,
            &addresses,
            Duration::from_millis(crate::memory::retrieval::STAGE_MS),
        )?,
    };
    let mut clients = RECALL_CLIENTS.lock().unwrap();
    clients.retain(|(k, _, _, _)| *k != key);
    clients.push((key, std::time::Instant::now(), addresses, client.clone()));
    Ok(client)
}
/// Resolve once, reject the entire answer if any address is forbidden, pin it
/// into the client to prevent DNS rebinding, and refuse every redirect/proxy.
pub async fn client(model: &Model) -> Result<reqwest::Client> {
    client_with_timeout(model, Duration::from_secs(4)).await
}
pub async fn client_with_timeout(model: &Model, timeout: Duration) -> Result<reqwest::Client> {
    client_at(&model.endpoint, model.placement, timeout).await
}
/// The same pinned client for a provider URL that is not a model endpoint,
/// such as its model list.
pub async fn client_at(
    url: &str,
    placement: Placement,
    timeout: Duration,
) -> Result<reqwest::Client> {
    if timeout.is_zero() || timeout > Duration::from_secs(180) {
        return Err(Error::Invalid);
    }
    let (url, addresses) = resolve(url, placement).await?;
    build(&url, &addresses, timeout)
}
async fn resolve(url: &str, placement: Placement) -> Result<(reqwest::Url, Resolved)> {
    let url = endpoint(url, placement)?;
    let host = url
        .host_str()
        .ok_or(Error::Invalid)?
        .trim_matches(['[', ']'])
        .to_owned();
    let port = url.port_or_known_default().ok_or(Error::Invalid)?;
    let mut addresses = tokio::time::timeout(
        Duration::from_secs(1),
        tokio::net::lookup_host((host.as_str(), port)),
    )
    .await
    .map_err(|_| Error::Timeout)?
    .map_err(|_| Error::Unavailable)?
    .collect::<Vec<_>>();
    if addresses.is_empty()
        || addresses.len() > 32
        || addresses.iter().any(|a| !allowed_ip(a.ip(), placement))
    {
        return Err(Error::Denied);
    }
    addresses.sort();
    addresses.dedup();
    Ok((url, addresses))
}
fn build(url: &reqwest::Url, addresses: &Resolved, timeout: Duration) -> Result<reqwest::Client> {
    let host = url
        .host_str()
        .ok_or(Error::Invalid)?
        .trim_matches(['[', ']']);
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(1))
        .resolve_to_addrs(host, addresses)
        .build()
        .map_err(|_| Error::Unavailable)
}
