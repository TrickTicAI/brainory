//! Voyage and explicitly allowlisted TEI contracts use the shared pinned client.
use super::*;
use crate::memory::{ports::Permit, providers::credentials::Material};
use time::OffsetDateTime;
#[derive(Clone)]
pub struct RateCard {
    pub model_revision: String,
    pub microusd_per_million_tokens: u64,
    pub expires_at: OffsetDateTime,
}
impl RateCard {
    pub(super) fn cost(&self, n: u64) -> Option<u64> {
        n.checked_mul(self.microusd_per_million_tokens)?
            .checked_add(999999)
            .map(|v| v / 1000000)
    }
}
#[derive(Clone)]
pub struct TeiContract {
    pub model: String,
    pub revision: String,
    pub endpoint: String,
    pub region: String,
    pub placement: Placement,
    pub require_auth: bool,
    /// Learned serving must attest the registered model and weights digest in
    /// X-Rerank-Model / X-Rerank-Revision. Bare TEI alone cannot attest weights.
    pub attest_weights: bool,
}
pub struct RerankAdapter {
    tei: Option<TeiContract>,
    rate: Option<RateCard>,
    openrouter: bool,
    test_endpoint: Option<String>,
}
/// One registry key can retain distinct incumbent and learned TEI services.
/// Each selection still has its own exact catalog and authentication.
pub struct TeiAdapters(Vec<RerankAdapter>);
impl TeiAdapters {
    pub fn new(contracts: Vec<(TeiContract, Option<RateCard>)>) -> Result<Self> {
        if contracts.is_empty() || contracts.len() > 8 {
            return Err(Error::Invalid);
        }
        let mut keys = std::collections::BTreeSet::new();
        let mut adapters = Vec::new();
        for (contract, rate) in contracts {
            if !keys.insert((
                contract.model.clone(),
                contract.revision.clone(),
                contract.endpoint.clone(),
                contract.region.clone(),
                serde_json::to_string(&contract.placement)?,
            )) {
                return Err(Error::Invalid);
            }
            adapters.push(RerankAdapter::tei(contract, rate)?);
        }
        Ok(Self(adapters))
    }
}
#[async_trait::async_trait]
impl adapters::Adapter for TeiAdapters {
    fn catalog(&self) -> Vec<adapters::CatalogEntry> {
        self.0.iter().flat_map(adapters::Adapter::catalog).collect()
    }
    fn synthetic_probe(&self, m: &Model) -> Value {
        self.0[0].synthetic_probe(m)
    }
    fn credential(&self, m: &Model) -> Option<&'static str> {
        self.0
            .iter()
            .find(|a| a.accepts(m))
            .and_then(|a| a.credential(m))
    }
    fn sends(&self, m: &Model, input: &Value) -> bool {
        self.0.iter().any(|a| a.sends(m, input))
    }
    fn estimate(&self, m: &Model, input: &Value) -> Option<u64> {
        self.0
            .iter()
            .find(|a| a.accepts(m))
            .and_then(|a| a.estimate(m, input))
    }
    async fn call(
        &self,
        p: &crate::memory::ports::Permit<'_>,
        m: &Model,
        c: Option<&Material>,
        input: &Value,
    ) -> std::result::Result<adapters::Reply, adapters::Failure> {
        let adapter = self
            .0
            .iter()
            .find(|a| a.accepts(m))
            .ok_or(adapters::Failure::Unavailable)?;
        adapter.call(p, m, c, input).await
    }
}
impl RerankAdapter {
    pub fn voyage(rate: Option<RateCard>) -> Self {
        Self {
            tei: None,
            rate,
            openrouter: false,
            test_endpoint: None,
        }
    }
    pub fn openrouter_voyage(rate: Option<RateCard>) -> Self {
        Self {
            tei: None,
            rate,
            openrouter: true,
            test_endpoint: None,
        }
    }
    pub fn tei(contract: TeiContract, rate: Option<RateCard>) -> Result<Self> {
        adapters::endpoint(&contract.endpoint, contract.placement)?;
        if contract.model.is_empty()
            || contract.model.len() > 200
            || contract.revision.is_empty()
            || contract.region.is_empty()
            || contract.placement == Placement::Cloud && !contract.require_auth
            || contract.attest_weights
                && !contract.revision.strip_prefix("sha256:").is_some_and(hash)
        {
            return Err(Error::Invalid);
        }
        Ok(Self {
            tei: Some(contract),
            rate,
            openrouter: false,
            test_endpoint: None,
        })
    }
    pub fn provider(&self) -> &'static str {
        if self.openrouter {
            OPENROUTER_PROVIDER
        } else if self.tei.is_some() {
            "tei-rerank"
        } else {
            "voyage-rerank"
        }
    }
    #[cfg(test)]
    pub(super) fn at(mut self, endpoint: String) -> Self {
        self.test_endpoint = Some(endpoint);
        self
    }
    fn accepts(&self, model: &Model) -> bool {
        model.capability == Capability::Rerank
            && model.provider == self.provider()
            && model.parameters.is_empty()
            && model.space.is_none()
            && self.catalog().iter().any(|c| {
                c.model == model.model
                    && c.revision == model.model_revision
                    && c.catalog_revision == model.catalog_revision
                    && c.endpoints.iter().any(|e| {
                        e.url == model.endpoint
                            && e.region == model.region
                            && e.placement == model.placement
                    })
            })
    }
    /// An explicitly installed unexpired card. It only estimates a cost where
    /// the provider reports none; no call needs it (ADR 0005).
    fn rate(&self, model: &Model) -> Option<RateCard> {
        self.rate
            .as_ref()
            .filter(|r| {
                r.model_revision == model.model_revision && r.expires_at > OffsetDateTime::now_utc()
            })
            .cloned()
    }
}
use adapters::Adapter;
#[async_trait::async_trait]
impl Adapter for RerankAdapter {
    fn catalog(&self) -> Vec<adapters::CatalogEntry> {
        let (models, endpoint, region, placement) = if let Some(c) = &self.tei {
            (
                vec![(c.model.as_str(), c.revision.as_str())],
                c.endpoint.as_str(),
                c.region.as_str(),
                c.placement,
            )
        } else if self.openrouter {
            (
                vec![
                    (OPENROUTER_MODEL, OPENROUTER_REVISION),
                    (OPENROUTER_LITE_MODEL, OPENROUTER_LITE_REVISION),
                ],
                OPENROUTER_ENDPOINT,
                REGION,
                Placement::Cloud,
            )
        } else {
            (
                vec![(VOYAGE_MODEL, VOYAGE_REVISION)],
                ENDPOINT,
                REGION,
                Placement::Cloud,
            )
        };
        models
            .into_iter()
            .map(|(model, revision)| adapters::CatalogEntry {
                model: model.into(),
                revision: revision.into(),
                catalog_revision: CATALOG.into(),
                capability: Capability::Rerank,
                allowed_parameters: vec![],
                endpoints: vec![adapters::Endpoint {
                    url: self
                        .test_endpoint
                        .clone()
                        .unwrap_or_else(|| endpoint.into()),
                    region: region.into(),
                    placement: if self.test_endpoint.is_some() {
                        Placement::SelfHosted
                    } else {
                        placement
                    },
                }],
            })
            .collect()
    }
    fn synthetic_probe(&self, _: &Model) -> Value {
        json!({"query":"Synthetic connection check",
        "documents":[{"id":"setup","text":"Synthetic connection check."}]})
    }
    fn credential(&self, _: &Model) -> Option<&'static str> {
        use crate::memory::providers::credentials as c;
        match &self.tei {
            Some(t) if t.require_auth => Some(c::TEI_RERANK),
            Some(_) => None,
            None if self.openrouter => Some(c::OPENROUTER),
            None => Some(c::VOYAGE),
        }
    }
    fn sends(&self, m: &Model, input: &Value) -> bool {
        self.accepts(m) && request(input).is_ok()
    }
    fn estimate(&self, m: &Model, input: &Value) -> Option<u64> {
        if !self.accepts(m) {
            return None;
        }
        let r = request(input).ok()?;
        if let Some(rate) = self.rate(m) {
            rate.cost(wire::tokens_upper(&r))
        } else if self
            .tei
            .as_ref()
            .is_some_and(|t| t.placement != Placement::Cloud)
        {
            Some(0)
        } else {
            None
        }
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
        let payload = wire::payload(m, input).map_err(|_| Failure::Unavailable)?;
        let require_auth = self.tei.as_ref().is_none_or(|t| t.require_auth);
        if require_auth && c.is_none() {
            return Err(Failure::Credentials);
        }
        let client = adapters::recall_client(m)
            .await
            .map_err(|_| Failure::NotSent)?;
        let mut call = client.post(&m.endpoint).json(&payload);
        if let Some(c) = c {
            let material = c.header().map_err(|_| Failure::Credentials)?;
            let mut bytes = b"Bearer ".to_vec();
            bytes.extend_from_slice(material.as_bytes());
            let header = reqwest::header::HeaderValue::from_bytes(&bytes);
            bytes.fill(0);
            let mut header = header.map_err(|_| Failure::Credentials)?;
            header.set_sensitive(true);
            call = call.header(reqwest::header::AUTHORIZATION, header);
        }
        let mut response = call
            .send()
            .await
            .map_err(|e| adapters::transport_failure(&e))?;
        match response.status().as_u16() {
            200 => {}
            status => return Err(adapters::http_status(status)),
        }
        if self.tei.as_ref().is_some_and(|t| t.attest_weights)
            && (response
                .headers()
                .get("x-rerank-model")
                .and_then(|v| v.to_str().ok())
                != Some(m.model.as_str())
                || response
                    .headers()
                    .get("x-rerank-revision")
                    .and_then(|v| v.to_str().ok())
                    != Some(m.model_revision.as_str()))
        {
            return Err(adapters::reported(
                adapters::Class::InvalidOutput,
                "rerank_response",
            ));
        }
        if response.content_length().is_some_and(|n| n > 65536) {
            return Err(adapters::reported(
                adapters::Class::InvalidOutput,
                "rerank_response",
            ));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| adapters::transport_failure(&e))?
        {
            if body.len() + chunk.len() > 65536 {
                return Err(adapters::reported(
                    adapters::Class::InvalidOutput,
                    "rerank_response",
                ));
            }
            body.extend_from_slice(&chunk);
        }
        wire::decode(m, input, &body, self.rate(m).as_ref())
            .map_err(|_| adapters::reported(adapters::Class::InvalidOutput, "rerank_response"))
    }
}
