//! Explicit API adapters and immutable encoding identities. Composition is opt-in.
use super::registry::{adapters, Error, Result};
use memory_protocol::memory::providers::{embeddings::*, *};
use serde_json::{json, Value};

mod http;
pub mod repository;
pub mod space;
#[cfg(test)]
mod tests;
mod wire;
pub use http::{ApiEmbedding, RateCard};

pub const CATALOG: &str = "ade.embedding-api.2026-09-29.v1";
pub const OPENROUTER: &str = "openrouter";
pub const OPENROUTER_VOYAGE: &str = "openrouter-voyage";
pub const OPENROUTER_VOYAGE_MODEL: &str = "voyageai/voyage-4-large";
pub const VOYAGE: &str = "voyage";
pub const OPENROUTER_MODEL: &str = "openai/text-embedding-3-small";
pub const VOYAGE_MODEL: &str = "voyage-4";
pub const OPENROUTER_ENDPOINT: &str = "https://openrouter.ai/api/v1/embeddings";
pub const VOYAGE_ENDPOINT: &str = "https://api.voyageai.com/v1/embeddings";
pub const REGION: &str = "provider-global";

pub fn contract(provider: &str) -> Result<AdapterContract> {
    let (model, dimensions, query, document) = match provider {
        OPENROUTER => (
            OPENROUTER_MODEL,
            vec![256, 512, 1024, 1536],
            "openai.text.v1",
            "openai.text.v1",
        ),
        VOYAGE => (
            VOYAGE_MODEL,
            vec![256, 512, 1024, 2048],
            "voyage.query.v1",
            "voyage.document.v1",
        ),
        OPENROUTER_VOYAGE => (
            OPENROUTER_VOYAGE_MODEL,
            vec![256, 512, 1024, 2048],
            "voyage.query.v1",
            "voyage.document.v1",
        ),
        _ => return Err(Error::Unavailable),
    };
    Ok(AdapterContract {
        provider: provider.into(),
        model: model.into(),
        model_revision: revision(provider)?.into(),
        catalog_revision: CATALOG.into(),
        supported_dimensions: dimensions,
        query_encoding: query.into(),
        document_encoding: document.into(),
        maximum_text_bytes: 8192,
    })
}

pub fn revision(provider: &str) -> Result<&'static str> {
    match provider {
        OPENROUTER => Ok("text-embedding-3-small.api-contract.v1"),
        VOYAGE => Ok("voyage-4.api-contract.v1"),
        OPENROUTER_VOYAGE => Ok("voyage-4-large.openrouter-contract.v1"),
        _ => Err(Error::Unavailable),
    }
}
fn request(input: &Value) -> Result<Encode> {
    let r: Encode = serde_json::from_value(input.clone())?;
    if r.texts.is_empty()
        || r.texts.len() > 8
        || r.texts
            .iter()
            .any(|s| s.trim().is_empty() || s.len() > 8192)
        || r.texts.iter().map(String::len).sum::<usize>() > 16384
    {
        return Err(Error::Invalid);
    }
    Ok(r)
}
