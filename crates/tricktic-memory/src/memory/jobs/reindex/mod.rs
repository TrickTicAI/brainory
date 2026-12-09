//! Previewed backfill on the durable memory queue, with separate read spaces.
use crate::memory::{
    domain::{self, Record},
    providers::{embeddings, registry::Providers},
    runtime_authority::RuntimeAuthority,
    store::items::{Access, AuthoritySelection, ItemStore, VISIBLE},
};
use memory_protocol::{
    memory::{
        jobs::{Purpose, Reference, SourceRef},
        providers::{embeddings::*, Cost, Model},
        Fence, Scope,
    },
    Uuid,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{PgPool, Postgres, Row, Transaction};
use std::sync::Arc;

mod account;
pub(in crate::memory) use account::owner_principal;
mod continuous;
mod controls;
pub mod family;
mod http;
mod lifecycle;
mod preview;
mod queue;
mod shadow;
mod source;
#[cfg(test)]
mod tests;
mod worker;

#[cfg(test)]
pub(crate) fn evaluation_document_text(record: &Record) -> String {
    source::text(record)
}

pub const KINDS: &[&str] = &["memory.reindex"];
/// Startup without custody/adapters advertises no usable provider handler.
pub fn register(_registry: &mut super::registry::Registry) {}
pub fn register_with(
    registry: &mut super::registry::Registry,
    service: Reindex,
) -> super::Result<()> {
    registry.register(
        super::registry::Descriptor {
            kind: KINDS[0],
            capability: "memory.manage_models",
            purpose: super::registry::PurposeClass::Management,
        },
        Arc::new(service),
    )
}
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("The embedding configuration is unavailable.")]
    Unavailable,
    #[error("The embedding scheduler is temporarily busy.")]
    Contention(&'static str),
    #[error("The embedding request is invalid.")]
    Invalid,
    #[error("Memory or settings changed. Review a new preview.")]
    Conflict,
    #[error("Embedding work is unavailable in this scope.")]
    NotFound,
    #[error("Current policy does not permit this embedding work.")]
    Denied,
    #[error("Embedding work is at capacity.")]
    Quota,
    #[error("Model calls are busy; this request was not sent.")]
    Busy,
    #[error("A provider call may already have been sent. Its receipt needs review.")]
    Unknown,
}
pub type Result<T> = std::result::Result<T, Error>;
impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        match e.as_database_error().and_then(|d| d.code()).as_deref() {
            Some("40P01") => Self::Contention("database_deadlock"),
            Some("55P03") => Self::Contention("database_lock_timeout"),
            Some("40001") => Self::Contention("database_serialization"),
            _ => Self::Unavailable,
        }
    }
}
impl From<serde_json::Error> for Error {
    fn from(_: serde_json::Error) -> Self {
        Self::Invalid
    }
}
impl From<crate::memory::store::items::Error> for Error {
    fn from(e: crate::memory::store::items::Error) -> Self {
        use crate::memory::store::items::Error as E;
        match e {
            E::Denied => Self::Denied,
            E::NotFound => Self::NotFound,
            E::Conflict | E::Expired => Self::Conflict,
            E::Invalid => Self::Invalid,
            _ => Self::Unavailable,
        }
    }
}
impl From<crate::memory::providers::registry::Error> for Error {
    fn from(e: crate::memory::providers::registry::Error) -> Self {
        use crate::memory::providers::registry::Error as E;
        match e {
            E::Denied => Self::Denied,
            E::NotFound => Self::NotFound,
            E::Conflict => Self::Conflict,
            E::Invalid | E::Response => Self::Invalid,
            E::Quota => Self::Quota,
            E::Busy => Self::Busy,
            E::Unknown => Self::Unknown,
            _ => Self::Unavailable,
        }
    }
}
#[derive(Clone)]
pub struct Reindex {
    pool: PgPool,
    store: ItemStore,
    providers: Providers,
    enabled: bool,
}
impl Reindex {
    pub fn new(pool: PgPool, selection: AuthoritySelection, providers: Providers) -> Self {
        let context = RuntimeAuthority::selected(pool, selection);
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
            enabled: context.enabled(),
        }
    }
    async fn access(&self, scope: &Scope, fence: &Fence, write: bool) -> Result<Access> {
        Ok(self
            .store
            .access(scope, fence, "memory.manage_models", write)
            .await?)
    }
    async fn space(&self, a: &mut Access, id: Uuid) -> Result<VectorSpace> {
        let (revision, model) = self.providers.embedding_selection(a, Some(id)).await?;
        let space = Self::stored_space(a, id).await?;
        if space.assignment_revision != revision || space.assignment != model {
            return Err(Error::Conflict);
        }
        Ok(space)
    }
    // Progress and cancellation remain available when a provider is disabled.
    // Dispatch and switching still require the current approved resolver above.
    async fn stored_space(a: &mut Access, id: Uuid) -> Result<VectorSpace> {
        let row = sqlx::query("SELECT assignment_revision,assignment,model_space FROM memory_embedding_spaces WHERE id=$1 AND binding_id=$2")
            .bind(id).bind(a.scope.binding_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        let space = VectorSpace {
            id,
            assignment_revision: row.try_get("assignment_revision")?,
            assignment: serde_json::from_value(row.try_get("assignment")?)?,
            encoding: serde_json::from_value(row.try_get("model_space")?)?,
        };
        if embeddings::space::validate(&space.assignment, space.assignment_revision)?
            != space.encoding
        {
            return Err(Error::Conflict);
        }
        Ok(space)
    }
    async fn pointer(a: &mut Access) -> Result<(Option<Uuid>, Option<Uuid>, i64)> {
        Ok(sqlx::query_as("SELECT space_id,previous_space_id,revision FROM memory_embedding_reads WHERE binding_id=$1 FOR UPDATE")
            .bind(a.scope.binding_id).fetch_optional(&mut *a.tx).await?.unwrap_or((None, None, 0)))
    }
}
fn mac(secret: Uuid, value: &Value) -> Result<String> {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    let mut h = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).map_err(|_| Error::Invalid)?;
    h.update(&serde_json::to_vec(value)?);
    Ok(hex::encode(h.finalize().into_bytes()))
}
fn reference(a: &Access, selection: &Selection, egress: i64) -> Reference {
    Reference {
        scope: a.scope.clone(),
        fence: a.fence.clone(),
        egress_revision: egress,
        workspace_id: selection.workspace_id,
        observation_id: selection.observation_id,
        sources: vec![],
        purpose: Purpose::Management,
    }
}
