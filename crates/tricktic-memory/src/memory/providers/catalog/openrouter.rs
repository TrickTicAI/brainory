//! OpenRouter's public model lists and the connected account's own list.
use super::{Kind, Listed, Price, Source, Unlisted};
use crate::memory::providers::{credentials::Material, registry::adapters};
use memory_protocol::memory::providers::Placement;
use serde_json::Value;
use std::time::Duration;

pub const SOURCE: &str = "openrouter";
pub const BASE: &str = "https://openrouter.ai/api/v1";
const MAX_LIST_BYTES: usize = 4 * 1024 * 1024;
const MAX_MODELS: usize = 5000;

pub struct OpenRouter {
    base: String,
    placement: Placement,
}
impl Default for OpenRouter {
    fn default() -> Self {
        Self {
            base: BASE.into(),
            placement: Placement::Cloud,
        }
    }
}
impl OpenRouter {
    #[cfg(test)]
    pub(crate) fn at(base: String) -> Self {
        Self {
            base,
            placement: Placement::SelfHosted,
        }
    }
    async fn fetch(&self, path: &str, key: Option<&Material>) -> Result<Vec<u8>, Unlisted> {
        let url = format!("{}{path}", self.base);
        let client = adapters::client_at(&url, self.placement, Duration::from_secs(4))
            .await
            .map_err(|_| Unlisted::Unavailable)?;
        let mut call = client.get(&url);
        if let Some(key) = key {
            let material = key.header().map_err(|_| Unlisted::Credentials)?;
            let mut bytes = b"Bearer ".to_vec();
            bytes.extend_from_slice(material.as_bytes());
            let header = reqwest::header::HeaderValue::from_bytes(&bytes);
            bytes.fill(0);
            let mut header = header.map_err(|_| Unlisted::Credentials)?;
            header.set_sensitive(true);
            call = call.header(reqwest::header::AUTHORIZATION, header);
        }
        let mut response = call.send().await.map_err(|_| Unlisted::Unavailable)?;
        match response.status().as_u16() {
            200 => {}
            401 | 403 => return Err(Unlisted::Credentials),
            _ => return Err(Unlisted::Unavailable),
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| Unlisted::Unavailable)? {
            if body.len() + chunk.len() > MAX_LIST_BYTES {
                return Err(Unlisted::Unavailable);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }
}
#[async_trait::async_trait]
impl Source for OpenRouter {
    fn credential(&self) -> &'static str {
        crate::memory::providers::credentials::OPENROUTER
    }
    async fn prices(&self) -> Result<Vec<Listed>, Unlisted> {
        let mut models = parse(&self.fetch("/models", None).await?, Kind::Generation)?;
        models.extend(parse(
            &self.fetch("/embeddings/models", None).await?,
            Kind::Embedding,
        )?);
        // The public list is never empty; an empty answer is not a price list.
        if models.is_empty() {
            return Err(Unlisted::Unavailable);
        }
        Ok(models)
    }
    async fn account(&self, key: &Material) -> Result<Vec<Listed>, Unlisted> {
        parse(
            &self.fetch("/models/user", Some(key)).await?,
            Kind::Generation,
        )
    }
}
fn identifier(v: &Value) -> Option<&str> {
    v.as_str()
        .filter(|s| !s.is_empty() && s.len() <= 200 && s.bytes().all(|b| b.is_ascii_graphic()))
}
/// A malformed entry is skipped; a malformed list is no list.
pub(super) fn parse(body: &[u8], kind: Kind) -> Result<Vec<Listed>, Unlisted> {
    let value: Value = serde_json::from_slice(body).map_err(|_| Unlisted::Unavailable)?;
    let data = value["data"].as_array().ok_or(Unlisted::Unavailable)?;
    if data.len() > MAX_MODELS {
        return Err(Unlisted::Unavailable);
    }
    Ok(data
        .iter()
        .filter_map(|m| {
            let model = identifier(&m["id"])?;
            Some(Listed {
                kind,
                model: model.into(),
                revision: identifier(&m["canonical_slug"]).unwrap_or(model).into(),
                name: m["name"]
                    .as_str()
                    .unwrap_or(model)
                    .chars()
                    .take(200)
                    .collect(),
                structured_output: m["supported_parameters"]
                    .as_array()
                    .is_some_and(|p| p.iter().any(|p| p == "structured_outputs")),
                price: price(&m["pricing"], kind),
            })
        })
        .collect())
}
/// Only plain per-token prices bound a call. A per-request fee, a negative
/// (router-decided) price or an unreadable number leaves the price unknown.
fn price(pricing: &Value, kind: Kind) -> Option<Price> {
    if pricing
        .get("request")
        .is_some_and(|v| per_million(v) != Some(0))
    {
        return None;
    }
    let input = per_million(&pricing["prompt"])?;
    let output = match kind {
        Kind::Generation => per_million(&pricing["completion"])?,
        Kind::Embedding => 0,
    };
    Some(Price {
        input_microusd_per_million_tokens: input,
        output_microusd_per_million_tokens: output,
    })
}
/// USD per token as a decimal string to micro-USD per million tokens, rounded
/// up. Exact decimal arithmetic: a price is never rounded down through a float.
pub(super) fn per_million(v: &Value) -> Option<u64> {
    let s = v.as_str()?;
    let (whole, fraction) = s.split_once('.').unwrap_or((s, ""));
    if whole.is_empty()
        || whole.len() > 6
        || fraction.len() > 30
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    // One USD per token is 10^12 micro-USD per million tokens.
    let mut value = whole.parse::<u128>().ok()?.checked_mul(1_000_000_000_000)?;
    let (kept, rest) = fraction.split_at(fraction.len().min(12));
    if !kept.is_empty() {
        value = value.checked_add(
            kept.parse::<u128>()
                .ok()?
                .checked_mul(10u128.pow(12 - kept.len() as u32))?,
        )?;
    }
    if rest.bytes().any(|b| b != b'0') {
        value = value.checked_add(1)?;
    }
    u64::try_from(value).ok()
}
