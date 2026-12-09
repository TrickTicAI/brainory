use super::*;
use crate::memory::{ports::Permit, providers::credentials::Material};
pub const ENDPOINT: &str = "https://openrouter.ai/api/v1/chat/completions";
#[derive(Clone)]
pub struct Contract {
    /// Exact reviewed OpenRouter path and local catalog receipt. No auto model.
    pub model: String,
    pub revision: String,
    pub catalog_revision: String,
    /// Exact upstream provider slug, independently selected for this assignment.
    pub provider: String,
    pub retention: Retention,
    pub max_output_tokens: u32,
    pub modes: Vec<Mode>,
}
pub struct OpenRouter {
    contract: Contract,
    endpoint: String,
    placement: Placement,
}
impl OpenRouter {
    pub fn new(contract: Contract) -> Result<Self> {
        if !contract.model.contains('/')
            || contract.model.contains(':')
            || [
                &contract.model,
                &contract.revision,
                &contract.catalog_revision,
                &contract.provider,
            ]
            .iter()
            .any(|s| s.is_empty() || s.len() > 200 || !s.bytes().all(|b| b.is_ascii_graphic()))
            || !(256..=8192).contains(&contract.max_output_tokens)
            || contract.modes.is_empty()
            || contract.modes.len() > Mode::ALL.len() + 1
            || contract
                .modes
                .iter()
                .enumerate()
                .any(|(i, m)| contract.modes[..i].contains(m))
        {
            return Err(Error::Invalid);
        }
        Ok(Self {
            contract,
            endpoint: ENDPOINT.into(),
            placement: Placement::Cloud,
        })
    }
    fn accepts(&self, m: &Model) -> bool {
        m.provider == "openrouter-generation"
            && m.model == self.contract.model
            && m.model_revision == self.contract.revision
            && m.catalog_revision == self.contract.catalog_revision
            && m.endpoint == self.endpoint
            && m.region == "global"
            && m.placement == self.placement
            && m.capability == Capability::StructuredGeneration
            && m.space.is_none()
            && m.parameters
                .keys()
                .all(|k| matches!(k.as_str(), "temperature" | "max_tokens"))
    }
    #[cfg(test)]
    pub(super) fn at(mut self, endpoint: String) -> Self {
        self.endpoint = endpoint;
        self.placement = Placement::SelfHosted;
        self
    }
}
#[async_trait::async_trait]
impl adapters::Adapter for OpenRouter {
    fn catalog(&self) -> Vec<adapters::CatalogEntry> {
        vec![adapters::CatalogEntry {
            model: self.contract.model.clone(),
            revision: self.contract.revision.clone(),
            catalog_revision: self.contract.catalog_revision.clone(),
            capability: Capability::StructuredGeneration,
            allowed_parameters: vec!["temperature".into(), "max_tokens".into()],
            endpoints: vec![adapters::Endpoint {
                url: self.endpoint.clone(),
                region: "global".into(),
                placement: self.placement,
            }],
        }]
    }
    fn generation_modes(&self, m: &Model) -> Vec<Mode> {
        if self.accepts(m) {
            self.contract
                .modes
                .iter()
                .copied()
                .filter(|mode| self.sends(m, &synthetic(*mode)))
                .collect()
        } else {
            vec![]
        }
    }
    fn generation_retention(&self, m: &Model) -> Option<Retention> {
        self.accepts(m).then_some(self.contract.retention)
    }
    fn synthetic_probe(&self, _: &Model) -> Value {
        synthetic(Mode::Distill)
    }
    fn credential(&self, _: &Model) -> Option<&'static str> {
        Some(crate::memory::providers::credentials::OPENROUTER)
    }
    fn sends(&self, m: &Model, input: &Value) -> bool {
        self.accepts(m) && wire::payload(&self.contract, m, input).is_ok()
    }
    async fn call(
        &self,
        p: &Permit<'_>,
        m: &Model,
        c: Option<&Material>,
        input: &Value,
    ) -> std::result::Result<adapters::Reply, adapters::Failure> {
        use adapters::Failure;
        if !p.internal || !self.sends(m, input) {
            return Err(Failure::Unavailable);
        }
        let payload = wire::payload(&self.contract, m, input).map_err(|_| Failure::Unavailable)?;
        send(p, m, c, &payload, input).await
    }
}
/// One bounded chat-completions request. The caller has already checked the
/// model and the payload.
pub(super) async fn send(
    p: &Permit<'_>,
    m: &Model,
    c: Option<&Material>,
    payload: &Value,
    input: &Value,
) -> std::result::Result<adapters::Reply, adapters::Failure> {
    use adapters::Failure;
    let material = c
        .ok_or(Failure::Credentials)?
        .header()
        .map_err(|_| Failure::Credentials)?;
    let mut bytes = b"Bearer ".to_vec();
    bytes.extend_from_slice(material.as_bytes());
    let header = reqwest::header::HeaderValue::from_bytes(&bytes);
    bytes.fill(0);
    let mut header = header.map_err(|_| Failure::Credentials)?;
    header.set_sensitive(true);
    let client = adapters::client_with_timeout(m, Duration::from_millis(MAX_TIMEOUT_MS.into()))
        .await
        .map_err(|_| Failure::NotSent)?;
    let mut response = client
        .post(&m.endpoint)
        .header(reqwest::header::AUTHORIZATION, header)
        .header("X-Title", "Remote-Session internal memory processing")
        .header("X-Remote-Session-Effect", p.effect_id.to_string())
        .json(payload)
        .send()
        .await
        .map_err(|e| {
            if e.is_connect() {
                Failure::NotSent
            } else {
                Failure::Unknown
            }
        })?;
    match response.status().as_u16() {
        401 | 403 => return Err(Failure::Credentials),
        402 | 429 => {
            return Err(Failure::Reported(adapters::Report {
                class: adapters::Class::Quota,
                subtype: "http_error",
                terminal_reason: None,
                api_error: None,
                api_status: Some(response.status().as_u16()),
                check: None,
                reset_at: super::reset::headers(response.headers()),
            }))
        }
        200 => {}
        status @ 500..=599 => return Err(adapters::http_status(status)),
        _ => return Err(Failure::Unknown),
    }
    if response
        .content_length()
        .is_some_and(|n| n > MAX_OUTPUT_BYTES as u64)
    {
        return Err(Failure::Unknown);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Failure::Unknown)? {
        if body.len() + chunk.len() > MAX_OUTPUT_BYTES {
            return Err(Failure::Unknown);
        }
        body.extend_from_slice(&chunk);
    }
    // Registry independently checks decoded content and preserves usage.
    wire::decode(m, input, &body).map_err(|_| Failure::Unknown)
}
