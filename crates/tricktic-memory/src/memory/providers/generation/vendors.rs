//! EX-34 direct vendor keys: OpenAI, Gemini, Grok and Anthropic generation
//! over the owner's own API key. Every service installs the four adapters
//! (EX-45, ADR 0004). The models are whatever the connected key's own list
//! has; the service keeps no price for them and reserves nothing against a
//! dollar ceiling, because the limit on a key is set at its vendor. A vendor
//! is used only once the owner connects a key and applies a model, and is
//! never a fallback for another vendor. The OpenAI, Gemini and Grok request
//! and reply shapes are ported from Metrix Writer
//! (`apps/api/src/cleanup/provider.rs` and `desktop_settings/cloud_check.rs`
//! at commit 12ca1e06b420888036d6f68a4d8cb63c8252a35c), with JSON mode replaced
//! by each vendor's schema-constrained output. Anthropic is written new.
use super::*;
use crate::memory::{
    ports::Permit,
    providers::{
        catalog::{Book, Kind},
        credentials::{self, Material},
    },
};
use adapters::{Adapter, Class, Failure, Report};
mod anthropic;
mod dialect;
mod gemini;
mod grok;
mod listing;
mod openai;
pub use listing::VendorModels;

pub const CATALOG: &str = "tricktic.direct-vendors.2026-10-11.v1";
/// Vendor replies carry reasoning items and signatures beside the answer; the
/// registry still bounds the decoded output.
const MAX_REPLY_BYTES: usize = 262_144;
/// The default output limit for direct vendor generation.
/// Reasoning is billed inside it.
const MAX_OUTPUT_TOKENS: u32 = 4096;
const MODEL_BYTES: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Vendor {
    OpenAi,
    Gemini,
    Grok,
    Anthropic,
}
impl Vendor {
    pub const ALL: [Self; 4] = [Self::OpenAi, Self::Gemini, Self::Grok, Self::Anthropic];
    /// The account credential provider: one sealed key per account (EX-17).
    pub fn account(self) -> &'static str {
        match self {
            Self::OpenAi => credentials::OPENAI,
            Self::Gemini => credentials::GEMINI,
            Self::Grok => credentials::GROK,
            Self::Anthropic => credentials::ANTHROPIC,
        }
    }
    pub fn from_account(account: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.account() == account)
    }
    /// The adapter's registry key and the assignment's `provider`.
    pub fn provider(self) -> &'static str {
        match self {
            Self::OpenAi => "openai-generation",
            Self::Gemini => "gemini-generation",
            Self::Grok => "grok-generation",
            Self::Anthropic => "anthropic-generation",
        }
    }
    /// The reviewed request contract. Vendors do not attest weights, so this
    /// is the assignment receipt, not an upstream model-version receipt.
    pub fn revision(self) -> &'static str {
        match self {
            Self::OpenAi => "openai.responses.json-schema.v1",
            Self::Gemini => "gemini.generate-content.json-schema.v1",
            Self::Grok => "xai.chat-completions.json-schema.v1",
            Self::Anthropic => "anthropic.messages.2023-06-01.json-schema.v1",
        }
    }
    /// Egress policy identity. Gemini names the model in the path, so its
    /// identity is the collection the model is appended to.
    pub fn endpoint(self) -> &'static str {
        match self {
            Self::OpenAi => "https://api.openai.com/v1/responses",
            Self::Gemini => "https://generativelanguage.googleapis.com/v1beta/models",
            Self::Grok => "https://api.x.ai/v1/chat/completions",
            Self::Anthropic => "https://api.anthropic.com/v1/messages",
        }
    }
    fn generate_url(self, endpoint: &str, model: &str) -> String {
        match self {
            Self::Gemini => format!("{endpoint}/{model}:generateContent"),
            _ => endpoint.to_owned(),
        }
    }
    /// The vendor's model listing: its cheapest authenticated request. It
    /// sends no prompt and costs nothing.
    fn models_url(self, endpoint: &str) -> Option<String> {
        let suffix = match self {
            Self::OpenAi => "/responses",
            Self::Gemini => return Some(endpoint.to_owned()),
            Self::Grok => "/chat/completions",
            Self::Anthropic => "/messages",
        };
        Some(format!("{}/models", endpoint.strip_suffix(suffix)?))
    }
    fn authorize(
        self,
        request: reqwest::RequestBuilder,
        key: &Material,
    ) -> std::result::Result<reqwest::RequestBuilder, Failure> {
        let text = std::str::from_utf8(&key.0).map_err(|_| Failure::Credentials)?;
        // A subscription login is not an API key and is never sent as one.
        if self == Self::Anthropic && text.starts_with("sk-ant-oat") {
            return Err(Failure::Credentials);
        }
        let mut bytes = if matches!(self, Self::OpenAi | Self::Grok) {
            b"Bearer ".to_vec()
        } else {
            Vec::new()
        };
        bytes.extend_from_slice(&key.0);
        let header = reqwest::header::HeaderValue::from_bytes(&bytes);
        bytes.fill(0);
        let mut header = header.map_err(|_| Failure::Credentials)?;
        header.set_sensitive(true);
        Ok(match self {
            Self::OpenAi | Self::Grok => request.header(reqwest::header::AUTHORIZATION, header),
            Self::Gemini => request.header("x-goog-api-key", header),
            Self::Anthropic => request
                .header("x-api-key", header)
                .header("anthropic-version", "2023-06-01"),
        })
    }
    fn payload(self, c: &Call) -> Value {
        match self {
            Self::OpenAi => openai::payload(c),
            Self::Gemini => gemini::payload(c),
            Self::Grok => grok::payload(c),
            Self::Anthropic => anthropic::payload(c),
        }
    }
    fn decode(self, v: &Value) -> Decoded {
        match self {
            Self::OpenAi => openai::decode(v),
            Self::Gemini => gemini::decode(v),
            Self::Grok => grok::decode(v),
            Self::Anthropic => anthropic::decode(v),
        }
    }
}

/// What a model is asked to spend on reasoning, as Metrix Writer's custom
/// models name it. `ProviderDefault` sends no reasoning parameter at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reasoning {
    ProviderDefault,
    Off,
    Minimal,
    Low,
    Medium,
    High,
}
impl Reasoning {
    /// The effort string OpenAI and xAI share.
    fn effort(self) -> Option<&'static str> {
        match self {
            Self::ProviderDefault => None,
            Self::Off => Some("none"),
            Self::Minimal => Some("minimal"),
            Self::Low => Some("low"),
            Self::Medium => Some("medium"),
            Self::High => Some("high"),
        }
    }
}

/// The reasoning setting EX-34 reviewed for a model: the lowest level it
/// accepts. This is a request hint only. It offers nothing and prices
/// nothing: any other model the key lists is asked with the vendor's own
/// default, and its live test decides whether it works.
fn reviewed_reasoning(model: &str) -> Reasoning {
    match model {
        "gpt-5.6-luna" | "gemini-3.8-flash" | "grok-4.3" | "grok-4.6" | "claude-haiku-5-5"
        | "claude-sonnet-5-5" => Reasoning::Low,
        _ => Reasoning::ProviderDefault,
    }
}
/// Metrix Writer's add-a-model-by-ID rule, without the publisher prefix that
/// only OpenRouter slugs carry. The ID is placed in a URL path for Gemini.
pub fn well_formed(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= MODEL_BYTES
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        && !model.contains("..")
        && !model.starts_with('.')
}

/// The vendor-neutral request each wire module renders.
struct Call<'a> {
    model: &'a str,
    max_output_tokens: u64,
    reasoning: Reasoning,
    prompt: String,
    evidence: String,
    name: String,
    schema: Value,
}
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// The model finished; `text` is its answer.
    Complete,
    Refused,
    /// EX-270: stopped at the output ceiling; `text` is the answer so far.
    Truncated,
    /// Cut off, filtered or shaped unlike the contract. Never a judgment.
    Unusable,
}
/// The provider response after extracting the structured answer.
struct Decoded {
    model: Option<String>,
    outcome: Outcome,
    text: String,
}

pub struct VendorGeneration {
    vendor: Vendor,
    /// The models connected keys list (`listing.rs`): what can be chosen.
    book: Book,
    endpoint: String,
    placement: Placement,
}
impl VendorGeneration {
    pub fn new(vendor: Vendor, book: Book) -> Self {
        Self {
            vendor,
            book,
            endpoint: vendor.endpoint().into(),
            placement: Placement::Cloud,
        }
    }
    /// Whether this is one of the vendor's models as this adapter calls it.
    /// The model ID is not checked against a list: a model the vendor does
    /// not serve fails at the vendor, on its live test or its next call.
    fn ours(&self, m: &Model) -> bool {
        m.provider == self.vendor.provider()
            && m.model_revision == self.vendor.revision()
            && m.catalog_revision == CATALOG
            && m.endpoint == self.endpoint
            && m.region == "global"
            && m.placement == self.placement
            && m.capability == Capability::StructuredGeneration
            && m.space.is_none()
            && m.parameters.iter().all(|(key, value)| {
                key == "max_tokens"
                    || (self.vendor == Vendor::OpenAi
                        && key == "reasoning_effort"
                        && value.as_str() == Some("low"))
            })
            && well_formed(&m.model)
    }
    fn payload(&self, m: &Model, input: &Value) -> Result<Value> {
        if !self.ours(m) {
            return Err(Error::Unavailable);
        }
        let r = request(input)?;
        // Match the serving subscription Writer's allowance when explicitly
        // requested. OpenAI counts reasoning inside the same output budget.
        let ceiling = if self.vendor == Vendor::OpenAi && r.mode.surface() == Surface::Distill {
            8192
        } else {
            u64::from(MAX_OUTPUT_TOKENS)
        };
        let max = m
            .parameters
            .get("max_tokens")
            .map_or(Some(MAX_OUTPUT_TOKENS.into()), Value::as_u64)
            .filter(|max| (256..=ceiling).contains(max))
            .ok_or(Error::Invalid)?;
        let payload = self.vendor.payload(&Call {
            model: &m.model,
            max_output_tokens: if r.mode.recall_time() {
                max.min(1024)
            } else if r.mode == Mode::Distill {
                max
            } else {
                max.min(u64::from(MAX_OUTPUT_TOKENS))
            },
            reasoning: if m.parameters.contains_key("reasoning_effort") {
                Reasoning::Low
            } else {
                reviewed_reasoning(&m.model)
            },
            prompt: prompts::prompt(r.mode),
            evidence: serde_json::to_string(&r.evidence)?,
            name: r.mode.schema_revision().replace('.', "_"),
            schema: dialect::schema(self.vendor, r.mode),
        });
        if serde_json::to_vec(&payload)?.len() > request_payload_limit(&r) {
            return Err(Error::Invalid);
        }
        Ok(payload)
    }
    fn decode(&self, m: &Model, input: &Value, body: &[u8]) -> Option<adapters::Reply> {
        let value: Value = serde_json::from_slice(body).ok()?;
        // The benchmark can collect billed tokens without retaining prompts or outputs.
        if let (Vendor::OpenAi, Some(usage)) = (self.vendor, value.get("usage")) {
            tracing::debug!(
                target: "memory_openai_usage",
                model = %m.model,
                input_tokens = usage["input_tokens"].as_u64(),
                cached_tokens = usage["input_tokens_details"]["cached_tokens"].as_u64(),
                output_tokens = usage["output_tokens"].as_u64(),
            );
        }
        let billed_tokens = match self.vendor {
            Vendor::Anthropic => anthropic::billed_tokens(&value),
            _ => None,
        };
        let d = self.vendor.decode(&value);
        // Vendors answer an alias with its dated snapshot. Anything else is a
        // substitution and reaches the registry as reported.
        let reported = d.model.unwrap_or_default();
        let snapshot = reported
            .strip_prefix(m.model.as_str())
            .and_then(|rest| rest.strip_prefix('-'))
            .is_some_and(|rest| {
                !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit() || b == b'-')
            });
        // EX-270: a Writer answer that is cut off or over a local limit keeps
        // its valid facts (`repair.rs`); a valid answer is never changed and
        // no model call is added.
        let writer = request(input).ok().filter(|r| repair::applies(r.mode));
        let value = match d.outcome {
            Outcome::Refused => json!({"output":null,"disposition":"refused"}),
            Outcome::Complete => {
                let mut output =
                    serde_json::from_str::<Value>(d.text.trim()).unwrap_or(Value::Null);
                if self.vendor == Vendor::Anthropic {
                    anthropic::expand_formation(&mut output);
                }
                if let Some(r) = &writer {
                    if let Some(fitted) = repair::fit(r, &output) {
                        output = fitted;
                    }
                }
                json!({"output":output})
            }
            Outcome::Truncated => {
                let output = writer.as_ref().and_then(|r| {
                    let mut output = repair::salvage(&d.text)?;
                    if self.vendor == Vendor::Anthropic {
                        anthropic::expand_formation(&mut output);
                    }
                    repair::fit(r, &output)
                });
                json!({"output":output})
            }
            Outcome::Unusable => json!({"output":null}),
        };
        Some(adapters::Reply {
            value,
            observed_model: if snapshot { m.model.clone() } else { reported },
            billed_tokens,
            observed_revision: self.vendor.revision().into(),
            // The vendor reports tokens, not money, and the service keeps no
            // price for them: the bill is the vendor's.
            cost: Cost::Unknown,
        })
    }
    /// The vendor's own model list for a connected key, read from the
    /// vendor's real address.
    pub fn models(vendor: Vendor) -> Option<VendorModels> {
        Some(VendorModels {
            vendor,
            url: vendor.models_url(vendor.endpoint())?,
            placement: Placement::Cloud,
        })
    }
    /// The same list from a stand-in for the vendor on this computer.
    pub fn local_models(vendor: Vendor, endpoint: &str) -> Result<VendorModels> {
        let (endpoint, placement) = Self::loopback(endpoint)?;
        Ok(VendorModels {
            vendor,
            url: vendor.models_url(&endpoint).ok_or(Error::Invalid)?,
            placement,
        })
    }
    /// Points the adapter at a stand-in for the vendor on this computer, for
    /// tests that run the built service. Only a loopback address is taken,
    /// so this can never send a key or a request anywhere else.
    pub fn local(mut self, endpoint: &str) -> Result<Self> {
        (self.endpoint, self.placement) = Self::loopback(endpoint)?;
        Ok(self)
    }
    fn loopback(endpoint: &str) -> Result<(String, Placement)> {
        let url = adapters::endpoint(endpoint, Placement::SelfHosted)?;
        let loopback = url
            .host_str()
            .and_then(|host| {
                host.trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .ok()
            })
            .is_some_and(|ip| ip.is_loopback());
        if url.scheme() != "http" || !loopback {
            return Err(Error::Denied);
        }
        Ok((endpoint.into(), Placement::SelfHosted))
    }
}
/// HTTP status determines the transport failure and retry behavior. Only
/// Anthropic also supplies a bounded, fixed-vocabulary diagnostic.
async fn response_error(vendor: Vendor, response: reqwest::Response) -> Failure {
    let mut report = http_error(response.status().as_u16(), response.headers());
    if vendor == Vendor::Anthropic {
        let (kind, reason) = anthropic::error_labels(response).await;
        report.api_error = Some(kind);
        report.check = Some(reason);
        tracing::debug!(target: "memory_anthropic_error", error_type = kind, reason_class = reason);
    }
    Failure::Reported(report)
}

fn http_error(status: u16, headers: &reqwest::header::HeaderMap) -> Report {
    Report {
        class: match status {
            401 | 403 => Class::Credentials,
            402 | 429 => Class::Quota,
            400 | 404 | 413 | 422 => Class::Rejected,
            408 | 504 => Class::Unknown,
            500..=599 => Class::Unavailable,
            _ => Class::Unknown,
        },
        subtype: "http_error",
        terminal_reason: None,
        api_error: None,
        api_status: Some(status),
        check: None,
        reset_at: super::reset::headers(headers),
    }
}
fn unreadable(check: &'static str) -> Report {
    Report {
        class: Class::Unknown,
        subtype: "unparseable",
        terminal_reason: None,
        api_error: None,
        api_status: Some(200),
        check: Some(check),
        reset_at: None,
    }
}
fn transport(e: reqwest::Error) -> Failure {
    if e.is_connect() {
        Failure::NotSent
    } else {
        Failure::Unknown
    }
}
#[async_trait::async_trait]
impl Adapter for VendorGeneration {
    /// What can be chosen: the models connected keys list now. A key's own
    /// list then narrows it for that account (`registry/settings/roles.rs`).
    fn catalog(&self) -> Vec<adapters::CatalogEntry> {
        self.book
            .all(self.vendor.account())
            .into_iter()
            .filter(|l| l.kind == Kind::Generation && well_formed(&l.model))
            .map(|l| adapters::CatalogEntry {
                model: l.model,
                revision: self.vendor.revision().into(),
                catalog_revision: CATALOG.into(),
                capability: Capability::StructuredGeneration,
                allowed_parameters: if self.vendor == Vendor::OpenAi {
                    vec!["max_tokens".into(), "reasoning_effort".into()]
                } else {
                    vec!["max_tokens".into()]
                },
                endpoints: vec![adapters::Endpoint {
                    url: self.endpoint.clone(),
                    region: "global".into(),
                    placement: self.placement,
                }],
            })
            .collect()
    }
    fn generation_modes(&self, m: &Model) -> Vec<Mode> {
        Mode::ALL
            .into_iter()
            .chain([Mode::BoundedRecall, Mode::TaskStartChoice])
            .filter(|mode| self.sends(m, &synthetic(*mode)))
            .collect()
    }
    /// An applied model keeps running when no key's list is held, as after
    /// a restart: only the shape of the assignment is checked here.
    fn offers(&self, m: &Model) -> bool {
        self.ours(m)
    }
    fn generation_retention(&self, m: &Model) -> Option<Retention> {
        self.ours(m).then_some(Retention::ProviderPolicyUnknown)
    }
    fn synthetic_probe(&self, _: &Model) -> Value {
        synthetic(Mode::Distill)
    }
    fn credential(&self, _: &Model) -> Option<&'static str> {
        Some(self.vendor.account())
    }
    /// The connected key's own model list narrows the offers (`listing.rs`).
    fn listing(&self) -> Option<&'static str> {
        Some(self.vendor.account())
    }
    /// The service keeps no price for a vendor model (ADR 0004), and the
    /// spending limit of a key is the one its owner sets at the vendor. The
    /// request and output sizes stay bounded, and the policy's request and
    /// concurrency limits still apply.
    fn sends(&self, m: &Model, input: &Value) -> bool {
        self.payload(m, input).is_ok()
    }
    fn key_check(&self, provider: &str) -> Option<Model> {
        (provider == self.vendor.account()).then(|| Model {
            provider: self.vendor.provider().into(),
            // The check lists models; it names none.
            model: "models".into(),
            model_revision: self.vendor.revision().into(),
            catalog_revision: CATALOG.into(),
            parameters: Default::default(),
            capability: Capability::StructuredGeneration,
            placement: self.placement,
            endpoint: self.endpoint.clone(),
            region: "global".into(),
            credential: None,
            space: None,
        })
    }
    async fn check_key(&self, m: &Model, key: &Material) -> std::result::Result<(), Failure> {
        if m.endpoint != self.endpoint || m.placement != self.placement {
            return Err(Failure::Unavailable);
        }
        let url = self
            .vendor
            .models_url(&m.endpoint)
            .ok_or(Failure::Unavailable)?;
        let client = adapters::client(m).await.map_err(|_| Failure::NotSent)?;
        let response = self
            .vendor
            .authorize(client.get(url), key)?
            .send()
            .await
            .map_err(transport)?;
        // The listing itself is discarded unread.
        match response.status().as_u16() {
            200 => Ok(()),
            _ => Err(response_error(self.vendor, response).await),
        }
    }
    async fn call(
        &self,
        p: &Permit<'_>,
        m: &Model,
        c: Option<&Material>,
        input: &Value,
    ) -> std::result::Result<adapters::Reply, Failure> {
        if !p.internal || !self.sends(m, input) {
            return Err(Failure::Unavailable);
        }
        let payload = self.payload(m, input).map_err(|_| Failure::Unavailable)?;
        let key = c.ok_or(Failure::Credentials)?;
        let client = adapters::client_with_timeout(m, Duration::from_millis(MAX_TIMEOUT_MS.into()))
            .await
            .map_err(|_| Failure::NotSent)?;
        let url = self.vendor.generate_url(&m.endpoint, &m.model);
        let mut response = self
            .vendor
            .authorize(client.post(url), key)?
            .json(&payload)
            .send()
            .await
            .map_err(transport)?;
        match response.status().as_u16() {
            200 => {}
            _ => return Err(response_error(self.vendor, response).await),
        }
        if response
            .content_length()
            .is_some_and(|n| n > MAX_REPLY_BYTES as u64)
        {
            return Err(Failure::Reported(unreadable("size")));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| Failure::Unknown)? {
            if body.len() + chunk.len() > MAX_REPLY_BYTES {
                return Err(Failure::Reported(unreadable("size")));
            }
            body.extend_from_slice(&chunk);
        }
        // An answer of the wrong shape is still returned, so its usage is
        // recorded; the registry checks the decoded output independently.
        self.decode(m, input, &body)
            .ok_or(Failure::Reported(unreadable("json")))
    }
}
