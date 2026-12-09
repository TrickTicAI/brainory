//! Isolated owned backend. No production router selects it and no error falls
//! back to Metrix. EX-CORE-31/32 own activation after all family gates qualify.
use crate::db::PgPool;
use crate::memory::domain::*;
use crate::memory::{
    control_plane::cutover_roster::runtime::RuntimeChecks, runtime_authority::RuntimeAuthority,
};
use memory_protocol::{
    memory::{Fence, Scope},
    Uuid,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Postgres, Transaction};
use time::OffsetDateTime;

mod access;
pub(in crate::memory) use access::{
    recheck_grant, validate_secondary_learning, validate_secondary_management,
};
mod dispatch;
mod durable;
mod effects;
pub mod family;
pub mod fixture;
pub mod metrix;
mod promote;
mod read;
mod staleness;
#[cfg(test)]
mod tests;
mod tombstone;
mod write;
pub use promote::ScopeReceipt;
pub use read::{LibraryQuery, Page};
pub use write::{Confirmation, Edit, Preview};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AuthoritySelection {
    #[default]
    Metrix,
    /// Only explicitly provisioned isolated fixture bindings can use this store.
    OwnedFixture,
    /// Real (non-fixture) bindings that an operator explicitly enabled.
    Serving,
}
#[derive(Clone)]
pub struct ItemStore {
    pool: PgPool,
    context: RuntimeAuthority,
}
impl ItemStore {
    pub fn new(pool: PgPool, selection: AuthoritySelection) -> Self {
        Self::with_context(RuntimeAuthority::selected(pool, selection))
    }
    pub(in crate::memory) fn with_context(context: RuntimeAuthority) -> Self {
        Self {
            pool: context.pool().clone(),
            context,
        }
    }
    pub(in crate::memory) fn context(&self) -> &RuntimeAuthority {
        &self.context
    }
}
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("owned authority unavailable")]
    Unavailable,
    #[error("memory resource not found")]
    NotFound,
    #[error("memory capability denied")]
    Denied,
    #[error("memory revision or policy changed")]
    Conflict,
    #[error("memory write rejected: suspected credential material")]
    SecretProhibited,
    #[error("memory request invalid")]
    Invalid,
    #[error("Memory lookup timed out. Retrying may help.")]
    Timeout,
    #[error("The memory provider timed out. Retrying may help.")]
    ProviderTimeout,
    #[error("The memory provider is unavailable. Retrying may help.")]
    ProviderUnavailable,
    #[error("Memory calls are rate limited. Retry later.")]
    RateLimited,
    #[error("Memory encountered an internal error. Retrying may help.")]
    Internal,
    #[error("memory snapshot expired")]
    Expired,
    #[error("memory family closure incomplete")]
    Incomplete,
}
impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        if e.as_database_error()
            .is_some_and(|d| d.is_unique_violation())
        {
            Self::Conflict
        } else if matches!(
            e,
            sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed | sqlx::Error::Io(_)
        ) || e.as_database_error().is_some_and(|d| {
            d.code().is_some_and(|code| {
                code.starts_with("08")
                    || matches!(
                        code.as_ref(),
                        "40001" | "40P01" | "55P03" | "57014" | "57P01" | "57P02" | "57P03"
                    )
            })
        }) {
            Self::Unavailable
        } else {
            Self::Internal
        }
    }
}
impl From<Invalid> for Error {
    fn from(error: Invalid) -> Self {
        if error.0 == "secret_prohibited" {
            Self::SecretProhibited
        } else {
            Self::Invalid
        }
    }
}
impl From<serde_json::Error> for Error {
    fn from(_: serde_json::Error) -> Self {
        Self::Invalid
    }
}
pub(in crate::memory) type Result<T> = std::result::Result<T, Error>;

/// Supplied by server-side Service-class bearer resolution, never caller JSON.
#[derive(Clone, Copy)]
pub(in crate::memory) struct ServiceIdentity {
    pub credential_id: Uuid,
    pub grant_id: Uuid,
}

pub(in crate::memory) struct PreparedFleet {
    pub access: Access,
    /// Desired membership from the same locked publication, not an ACK.
    pub desired: crate::memory::control_plane::cutover_roster::Component,
    pub origin: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::memory) enum AccessPurpose {
    Ordinary,
    /// Queue metadata and provider admission; never mutates source content.
    JobAdmission,
    /// Internal candidate reads only; must re-admit before provider/delivery.
    SelectionRead,
    /// The bounded DB-only handler commit, including read-only replay jobs.
    JobCommit,
    /// Recall that may publish repeat-session learning and advance the snapshot.
    RecallFeedback,
    ClosedFleetPreparation,
    ClosedImport,
    ClosedAgentMetadata {
        grant_id: Uuid,
        credential_id: Uuid,
    },
}

impl AccessPurpose {
    fn ordinary(self) -> bool {
        matches!(
            self,
            Self::Ordinary
                | Self::JobAdmission
                | Self::SelectionRead
                | Self::JobCommit
                | Self::RecallFeedback
        )
    }
}

pub(in crate::memory) struct Access {
    pub(in crate::memory) business: Option<super::business_context::integration::Authority>,
    pub(in crate::memory) tx: Transaction<'static, Postgres>,
    // Only closed Fleet preparation currently supplies non-fixture checks.
    pub(in crate::memory) runtime_checks: Option<RuntimeChecks>,
    pub(in crate::memory) purpose: AccessPurpose,
    pub(in crate::memory) scope: Scope,
    pub(in crate::memory) fence: Fence,
    pub(in crate::memory) snapshot: i64,
    pub(in crate::memory) secret: Uuid,
    pub(in crate::memory) deadline: Option<OffsetDateTime>,
}
#[derive(sqlx::FromRow)]
pub(in crate::memory) struct Stored {
    pub(in crate::memory) id: String,
    pub(in crate::memory) lineage_id: Uuid,
    pub(in crate::memory) revision: i64,
    pub(in crate::memory) recorded_until: Option<OffsetDateTime>,
    pub(in crate::memory) successor_id: Option<String>,
    pub(in crate::memory) payload: Value,
}
pub(in crate::memory) const VISIBLE: &str = "SELECT v.id,v.lineage_id,v.revision,v.recorded_until,v.successor_id,v.payload FROM memory_item_versions v WHERE v.tenant_id=$1 AND v.binding_id=$2 AND v.payload IS NOT NULL AND v.sensitivity=ANY($3) AND NOT EXISTS(SELECT 1 FROM memory_item_versions d WHERE d.tenant_id=v.tenant_id AND d.lineage_id=v.lineage_id AND d.status='deleted') AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=v.tenant_id AND f.lineage_id=v.lineage_id)";
pub(in crate::memory) fn formatted(t: OffsetDateTime) -> String {
    t.format(&time::format_description::well_known::Rfc3339)
        .expect("valid database timestamp")
}
fn key(r: &Record, binding: Uuid) -> Uuid {
    match &r.applicability {
        Applicability::Workspace { observation } => observation.workspace_id,
        _ => binding,
    }
}
