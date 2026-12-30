//! Explicitly composed reranking and owned offline artifact lifecycle.
use super::registry::{adapters, Error, Providers, Result};
use crate::memory::{
    domain,
    runtime_authority::RuntimeAuthority,
    store::items::{Access, AuthoritySelection, ItemStore},
};
use memory_protocol::{
    memory::{
        jobs::{Reference, SourceRef},
        providers::{rerank::*, *},
        Fence, Scope,
    },
    Uuid,
};
use serde_json::{json, Value};
use sqlx::{PgPool, Row};
mod artifacts;
mod dispatch;
pub mod evaluation;
pub mod family;
mod http;
mod rank;
mod scale;
pub(in crate::memory) use rank::Budget;
pub use rank::Outcome;
pub(in crate::memory) use scale::{fits, QueryKind};
pub use scale::{LITE_GLOBAL_CANDIDATES, LITE_OWNER_RULES};
pub mod retrieval;
pub(crate) mod source;
#[cfg(test)]
mod tests;
mod wire;
pub use http::{RateCard, RerankAdapter, TeiAdapters, TeiContract};
pub const VOYAGE_MODEL: &str = "rerank-2.5";
pub const VOYAGE_REVISION: &str = "rerank-2.5.api-contract.v1";
pub const CATALOG: &str = "ade.rerank.2026-09-30.v1";
pub const ENDPOINT: &str = "https://api.voyageai.com/v1/rerank";
pub const REGION: &str = "provider-global";
pub const OPENROUTER_PROVIDER: &str = "openrouter-voyage-rerank";
pub const OPENROUTER_MODEL: &str = "voyageai/rerank-3";
pub const OPENROUTER_REVISION: &str = "rerank-3.openrouter-contract.v1";
/// EX-310: the cheaper model of the same provider. OpenRouter also lists both
/// as `mongodb/...`; the `voyageai/` names are the ones this release pins.
pub const OPENROUTER_LITE_MODEL: &str = "voyageai/rerank-3-lite";
pub const OPENROUTER_LITE_REVISION: &str = "rerank-3-lite.openrouter-contract.v1";
pub const OPENROUTER_ENDPOINT: &str = "https://openrouter.ai/api/v1/rerank";
/// Asked recall, evaluation, and owner-rule batches use the ordinary window.
pub const DEFAULT_CANDIDATES: usize = 24;
/// Only the task-start lookup uses the full wire window.
pub const MAX_CANDIDATES: usize = 33;
pub const MAX_QUERY_BYTES: usize = 4000;
pub const MAX_DOCUMENT_BYTES: usize = 4000;
const MAX_REQUEST_BYTES: usize = 32_768;

#[derive(Clone)]
pub struct Rerank {
    pool: PgPool,
    pub(crate) store: ItemStore,
    pub(crate) providers: Providers,
}
impl Rerank {
    pub fn new(pool: PgPool, authority: AuthoritySelection, providers: Providers) -> Self {
        let context = RuntimeAuthority::selected(pool, authority);
        // Legacy fixture constructor also fails closed on mixed runtime roots.
        let (context, providers) = if context.same_context(providers.context()) {
            (context, providers)
        } else {
            (
                RuntimeAuthority::unavailable(context.pool().clone()),
                providers.without_authority(),
            )
        };
        Self::compose(context, providers)
    }
    pub fn with_context(context: RuntimeAuthority, providers: Providers) -> Result<Self> {
        if !context.enabled() || !context.same_context(providers.context()) {
            return Err(Error::Unavailable);
        }
        Ok(Self::compose(context, providers))
    }
    fn compose(context: RuntimeAuthority, providers: Providers) -> Self {
        Self {
            store: context.store(),
            pool: context.pool().clone(),
            providers,
        }
    }
    async fn management(&self, scope: &Scope, fence: &Fence, write: bool) -> Result<Access> {
        Ok(self
            .store
            .access(scope, fence, "memory.manage_models", write)
            .await?)
    }
}
pub(crate) fn request(v: &Value) -> Result<Request> {
    let r: Request = serde_json::from_value(v.clone())?;
    let mut ids = std::collections::BTreeSet::new();
    if r.query.trim().is_empty()
        || r.query.len() > MAX_QUERY_BYTES
        || r.documents.is_empty()
        || r.documents.len() > MAX_CANDIDATES
        || serde_json::to_vec(v)?.len() > MAX_REQUEST_BYTES
        || r.documents.iter().any(|d| {
            d.id.is_empty()
                || d.id.len() > 128
                || !ids.insert(&d.id)
                || d.text.trim().is_empty()
                || d.text.len() > MAX_DOCUMENT_BYTES
        })
    {
        return Err(Error::Invalid);
    }
    Ok(r)
}
pub(crate) fn response(input: &Value, value: &Value) -> Result<()> {
    let r = request(input)?;
    let reply: Response = serde_json::from_value(value.clone())?;
    let mut ids = std::collections::BTreeSet::new();
    if reply.scores.len() != r.documents.len()
        || reply.scores.iter().any(|s| {
            !s.score.is_finite()
                || !(0.0..=1.0).contains(&s.score)
                || !ids.insert(&s.id)
                || !r.documents.iter().any(|d| d.id == s.id)
        })
    {
        return Err(Error::Response);
    }
    if let Some(memory_protocol::memory::providers::embeddings::Usage::Reported {
        input_tokens,
        total_tokens,
    }) = reply.usage
    {
        if input_tokens == 0 || total_tokens < input_tokens || total_tokens > wire::tokens_upper(&r)
        {
            return Err(Error::Response);
        }
    }
    Ok(())
}
fn digest(value: &Value) -> Result<String> {
    use sha2::{Digest, Sha256};
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(value)?)))
}
fn hash(v: &str) -> bool {
    v.len() == 64
        && v.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
