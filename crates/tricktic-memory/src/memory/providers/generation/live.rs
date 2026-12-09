//! OpenRouter structured generation for any model the connected account lists
//! (EX-32, ADR 0001). The model is not reviewed in code: it must be listed
//! with structured output and pass the live test of every mode in its role
//! before it can be applied. No price is needed and none is sent (ADR 0005).
//! Prompts, schemas, local validation and admission are those of every other
//! adapter.
use super::*;
use crate::memory::{
    ports::Permit,
    providers::{
        catalog::{self, openrouter::SOURCE, Book, Kind},
        credentials::Material,
    },
};

pub const PROVIDER: &str = "openrouter-generation";
pub const CATALOG: &str = "tricktic.openrouter-live.v1";
const MAX_OUTPUT_TOKENS: u32 = 8192;

pub struct OpenRouterLive {
    book: Book,
    endpoint: String,
    placement: Placement,
}
impl OpenRouterLive {
    pub fn new(book: Book) -> Self {
        Self {
            book,
            endpoint: http::ENDPOINT.into(),
            placement: Placement::Cloud,
        }
    }
    #[cfg(test)]
    pub(super) fn at(mut self, endpoint: String) -> Self {
        self.endpoint = endpoint;
        self.placement = Placement::SelfHosted;
        self
    }
    /// Variant ids such as `:free` or `:batch` are different services. A
    /// model is usable whether or not the provider lists a price for it.
    fn usable(l: &catalog::Listed) -> bool {
        l.kind == Kind::Generation
            && l.structured_output
            && l.model.contains('/')
            && !l.model.contains(':')
    }
    fn listed(&self, m: &Model) -> bool {
        if m.provider != PROVIDER
            || m.catalog_revision != CATALOG
            || m.endpoint != self.endpoint
            || m.region != "global"
            || m.placement != self.placement
            || m.capability != Capability::StructuredGeneration
            || m.space.is_some()
            || !m
                .parameters
                .keys()
                .all(|k| matches!(k.as_str(), "temperature" | "max_tokens"))
        {
            return false;
        }
        // A model the provider moved to other weights needs a new test.
        self.book
            .listed(SOURCE, &m.model)
            .is_some_and(|l| l.revision == m.model_revision && Self::usable(&l))
    }
    /// The upstream provider is not pinned and no highest price is sent
    /// (ADR 0005): OpenRouter picks the route at its own prices, and the
    /// spending limit is the one set on the key there.
    fn payload(&self, m: &Model, input: &Value) -> Result<Value> {
        let contract = Contract {
            model: m.model.clone(),
            revision: m.model_revision.clone(),
            catalog_revision: CATALOG.into(),
            provider: String::new(),
            retention: Retention::CollectionDenied,
            max_output_tokens: MAX_OUTPUT_TOKENS,
            modes: Mode::ALL.to_vec(),
        };
        let mut payload = wire::payload(&contract, m, input)?;
        payload["provider"] =
            json!({"allow_fallbacks":false,"require_parameters":true,"data_collection":"deny"});
        Ok(payload)
    }
}
#[async_trait::async_trait]
impl adapters::Adapter for OpenRouterLive {
    fn catalog(&self) -> Vec<adapters::CatalogEntry> {
        self.book
            .all(SOURCE)
            .into_iter()
            .filter(Self::usable)
            .map(|l| adapters::CatalogEntry {
                model: l.model,
                revision: l.revision,
                catalog_revision: CATALOG.into(),
                capability: Capability::StructuredGeneration,
                allowed_parameters: vec!["temperature".into(), "max_tokens".into()],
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
            .filter(|mode| self.sends(m, &synthetic(*mode)))
            .collect()
    }
    fn generation_retention(&self, m: &Model) -> Option<Retention> {
        self.listed(m).then_some(Retention::CollectionDenied)
    }
    fn synthetic_probe(&self, _: &Model) -> Value {
        synthetic(Mode::Distill)
    }
    fn credential(&self, _: &Model) -> Option<&'static str> {
        Some(crate::memory::providers::credentials::OPENROUTER)
    }
    fn listing(&self) -> Option<&'static str> {
        Some(SOURCE)
    }
    fn sends(&self, m: &Model, input: &Value) -> bool {
        self.listed(m) && self.payload(m, input).is_ok()
    }
    async fn call(
        &self,
        p: &Permit<'_>,
        m: &Model,
        c: Option<&Material>,
        input: &Value,
    ) -> std::result::Result<adapters::Reply, adapters::Failure> {
        use adapters::Failure;
        if !p.internal || !self.listed(m) {
            return Err(Failure::Unavailable);
        }
        let payload = self.payload(m, input).map_err(|_| Failure::Unavailable)?;
        let mut reply = http::send(p, m, c, &payload, input).await?;
        // OpenRouter may name the listed model by its dated slug. Any other
        // model is a substitution the registry rejects.
        if reply.observed_model == m.model_revision {
            reply.observed_model = m.model.clone();
        }
        Ok(reply)
    }
}
