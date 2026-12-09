//! Embedding transports. A price is never needed to send a call (ADR 0005):
//! the provider's listed price, or an explicitly installed unexpired card,
//! only estimates a cost where the provider reports none.
use super::*;
use crate::memory::{ports::Permit, providers::credentials::Material};
use time::OffsetDateTime;

#[derive(Clone, Debug)]
pub struct RateCard {
    pub model_revision: String,
    pub microusd_per_million_tokens: u64,
    pub expires_at: OffsetDateTime,
}
impl RateCard {
    pub(super) fn cost(&self, tokens: u64) -> Option<u64> {
        tokens
            .checked_mul(self.microusd_per_million_tokens)?
            .checked_add(999_999)
            .map(|v| v / 1_000_000)
    }
}
pub struct ApiEmbedding {
    provider: &'static str,
    repository_spend: Option<repository::Spend>,
    rate: Option<RateCard>,
    quote: Option<crate::memory::providers::catalog::Quote>,
    endpoint: String,
    placement: Placement,
}
impl ApiEmbedding {
    pub fn openrouter_voyage(rate: Option<RateCard>) -> Self {
        Self {
            provider: OPENROUTER_VOYAGE,
            rate,
            quote: None,
            repository_spend: None,
            endpoint: OPENROUTER_ENDPOINT.into(),
            placement: Placement::Cloud,
        }
    }
    pub fn repository(spend: repository::Spend) -> Self {
        Self {
            repository_spend: Some(spend),
            ..Self::openrouter_voyage(None)
        }
    }
    pub fn openrouter(rate: Option<RateCard>) -> Self {
        Self {
            provider: OPENROUTER,
            rate,
            quote: None,
            repository_spend: None,
            endpoint: OPENROUTER_ENDPOINT.into(),
            placement: Placement::Cloud,
        }
    }
    pub fn voyage(rate: Option<RateCard>) -> Self {
        Self {
            provider: VOYAGE,
            rate,
            quote: None,
            repository_spend: None,
            endpoint: VOYAGE_ENDPOINT.into(),
            placement: Placement::Cloud,
        }
    }
    /// Estimates this adapter's cost from the provider's list while it
    /// reports a price. Such a price does not expire.
    pub fn quoted(mut self, quote: crate::memory::providers::catalog::Quote) -> Self {
        self.quote = Some(quote);
        self
    }
    fn rate(&self, model: &Model) -> Option<RateCard> {
        if let Some(quote) = &self.quote {
            return quote.microusd_per_million_tokens().map(|price| RateCard {
                model_revision: model.model_revision.clone(),
                microusd_per_million_tokens: price,
                expires_at: OffsetDateTime::now_utc() + time::Duration::days(1),
            });
        }
        self.rate
            .as_ref()
            .filter(|r| {
                r.model_revision == model.model_revision && r.expires_at > OffsetDateTime::now_utc()
            })
            .cloned()
    }
    fn accepts(&self, model: &Model) -> Result<()> {
        if model.provider != self.provider
            || model.endpoint != self.endpoint
            || model.region != REGION
            || model.placement != self.placement
        {
            return Err(Error::Invalid);
        }
        space::validate(model, 1).map(|_| ())
    }
    #[cfg(test)]
    pub(crate) fn at(mut self, endpoint: String) -> Self {
        self.endpoint = endpoint;
        self.placement = Placement::SelfHosted;
        self
    }
}
#[async_trait::async_trait]
impl adapters::Adapter for ApiEmbedding {
    fn catalog(&self) -> Vec<adapters::CatalogEntry> {
        vec![adapters::CatalogEntry {
            model: contract(self.provider).expect("fixed adapter").model,
            revision: revision(self.provider).expect("fixed adapter").into(),
            catalog_revision: CATALOG.into(),
            capability: Capability::Embedding,
            endpoints: vec![adapters::Endpoint {
                url: self.endpoint.clone(),
                region: REGION.into(),
                placement: self.placement,
            }],
            allowed_parameters: vec!["dimensions".into()],
        }]
    }
    fn synthetic_probe(&self, model: &Model) -> Value {
        json!({"texts":["Synthetic memory connection check."],"purpose":"document","dimensions":model.parameters.get("dimensions")})
    }
    fn credential(&self, _: &Model) -> Option<&'static str> {
        Some(if self.provider == VOYAGE {
            crate::memory::providers::credentials::VOYAGE
        } else {
            crate::memory::providers::credentials::OPENROUTER
        })
    }
    fn sends(&self, model: &Model, input: &Value) -> bool {
        self.accepts(model).is_ok() && wire::payload(model, input).is_ok()
    }
    fn estimate(&self, model: &Model, input: &Value) -> Option<u64> {
        if !self.sends(model, input) {
            return None;
        }
        let r = request(input).ok()?;
        self.rate(model)?.cost(wire::tokens_upper(&r))
    }
    async fn call(
        &self,
        permit: &Permit<'_>,
        model: &Model,
        credential: Option<&Material>,
        input: &Value,
    ) -> std::result::Result<adapters::Reply, adapters::Failure> {
        use adapters::Failure;
        if !permit.internal || !self.sends(model, input) {
            return Err(Failure::Unavailable);
        }
        let mut payload = wire::payload(model, input).map_err(|_| Failure::Unavailable)?;
        let material = credential
            .ok_or(Failure::Credentials)?
            .header()
            .map_err(|_| Failure::Credentials)?;
        let mut bytes = b"Bearer ".to_vec();
        bytes.extend_from_slice(material.as_bytes());
        let header = reqwest::header::HeaderValue::from_bytes(&bytes);
        bytes.fill(0);
        let mut header = header.map_err(|_| Failure::Credentials)?;
        header.set_sensitive(true);
        let client = adapters::recall_client(model)
            .await
            .map_err(|_| Failure::NotSent)?;
        let reservation = if let Some(spend) = &self.repository_spend {
            let r = request(input).map_err(|_| Failure::Unavailable)?;
            payload["provider"]["max_price"] = json!({"prompt":0.12,"completion":0,"request":0});
            Some(
                spend
                    .reserve(
                        &permit.reference.scope.upstream_project_id,
                        wire::tokens_upper(&r),
                    )
                    .await?,
            )
        } else {
            None
        };
        let mut response = client
            .post(&model.endpoint)
            .header(reqwest::header::AUTHORIZATION, header)
            .header("X-Title", "Remote-Session memory")
            .json(&payload)
            .send()
            .await
            .map_err(|e| adapters::transport_failure(&e))?;
        match response.status().as_u16() {
            200 => {}
            status => return Err(adapters::http_status(status)),
        }
        // Eight 2048-dimensional f64 vectors may exceed 64 KiB as JSON.
        const MAX_RESPONSE: usize = 512 * 1024;
        if response
            .content_length()
            .is_some_and(|n| n > MAX_RESPONSE as u64)
        {
            return Err(adapters::reported(
                adapters::Class::InvalidOutput,
                "response_too_large",
            ));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| adapters::transport_failure(&e))?
        {
            if body.len() + chunk.len() > MAX_RESPONSE {
                return Err(adapters::reported(
                    adapters::Class::InvalidOutput,
                    "response_too_large",
                ));
            }
            body.extend_from_slice(&chunk);
        }
        let reply = wire::decode_checked(model, input, &body, self.rate(model).as_ref())
            .map_err(|subtype| wire::failure(input, &body, subtype))?;
        if let Some(reservation) = reservation {
            reservation.settle(&reply.cost).await?;
        }
        Ok(reply)
    }
}
