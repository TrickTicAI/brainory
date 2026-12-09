//! Shared concrete local deletion hooks for closed fixtures. These observations
//! exclude external/managed copies and never constitute global recovery proof.
use crate::memory::{
    candidates, capture, clients, context, documents,
    evidence::Evidence,
    graph,
    jobs::{self, processing::consolidation},
    local_sync,
    providers::{registry, rerank},
    reference, retrieval,
    store::items::{self, AuthoritySelection, ItemStore},
};
use memory_protocol::{
    memory::{Fence, Mode, Scope},
    Uuid,
};
use sqlx::PgPool;
use std::time::Duration;
mod leaves;

pub const FAMILIES: [&str; 17] = [
    items::family::REGISTRATION.family,
    retrieval::family::REGISTRATION.family,
    candidates::family::REGISTRATION.family,
    capture::family::FAMILY,
    documents::family::FAMILY,
    local_sync::family::FAMILY,
    consolidation::family::FAMILY,
    graph::family::FAMILY,
    reference::family::FAMILY,
    context::family::FAMILY,
    Evidence::FAMILIES[0],
    Evidence::FAMILIES[1],
    clients::family::FAMILY,
    jobs::family::FAMILY,
    registry::family::FAMILY,
    jobs::reindex::family::REGISTRATION.family,
    rerank::family::FAMILY,
];
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Absent,
    NoSelectedClients,
    Pending,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observation {
    pub family: &'static str,
    pub state: State,
}
#[derive(Debug, thiserror::Error)]
#[error("local deletion family incomplete or unavailable")]
pub struct Failure {
    pub family: &'static str,
    pub cause: jobs::Error,
}
impl Failure {
    pub fn stage(&self) -> &'static str {
        match self.family {
            "D1.items_versions_sources" => "family_items",
            "D1.retrieval_derived" => "family_derived",
            "D2.candidates_reviews_approvals" => "family_candidates",
            "D3.capture" => "family_capture",
            "D3.documents" => "family_documents",
            "D3.local_sync" => "family_local_sync",
            "D3.consolidation_reflection" => "family_consolidation",
            "D4.graph" => "family_graph",
            "D5.references" => "family_references",
            "D5.context" => "family_context",
            "D6.operational" => "family_operational",
            "D7.quality" => "family_quality",
            "D8.clients_grants" => "family_clients",
            "D9.jobs" => "family_jobs",
            "D10.providers" => "family_providers",
            "D10.embeddings" => "family_embeddings",
            "D10.rerank" => "family_rerank",
            "timeout" => "cleanup_timeout",
            _ => "cleanup_state",
        }
    }
}
type Result<T> = std::result::Result<T, Failure>;
fn fail(family: &'static str, cause: impl Into<jobs::Error>) -> Failure {
    Failure {
        family,
        cause: cause.into(),
    }
}

pub struct LocalFamilies {
    pool: PgPool,
    store: ItemStore,
    selection: AuthoritySelection,
    /// EX-63: an owner's erase on an open project. Its memory keeps serving
    /// other data while the fenced lineages are cleaned, so the closed-state
    /// and stable-snapshot checks of a recovery replay do not apply; every
    /// family still runs its own grant, fence and erasure checks.
    open: bool,
}
impl LocalFamilies {
    pub const FAMILY_COUNT: i64 = FAMILIES.len() as i64;
    pub fn fixture(pool: PgPool) -> Self {
        Self {
            store: ItemStore::new(pool.clone(), AuthoritySelection::OwnedFixture),
            pool,
            selection: AuthoritySelection::OwnedFixture,
            open: false,
        }
    }
    /// The families of an open project, with the store's own authority.
    pub(crate) fn open(pool: PgPool, selection: AuthoritySelection) -> Self {
        Self {
            store: ItemStore::new(pool.clone(), selection),
            pool,
            selection,
            open: true,
        }
    }
    /// This guard derives fixture/closed state and job membership under actual
    /// owner-grant locks. The external ledger head remains the caller's separate
    /// responsibility. Later jobs may have advanced the current deletion fence.
    async fn guard(&self, scope: &Scope, fence: &Fence, job: Uuid) -> jobs::Result<i64> {
        let mut a = self
            .store
            .access(scope, fence, "memory.erase", true)
            .await?;
        let ready: bool = sqlx::query_scalar(
            "SELECT restore_ready FROM memory_item_store_state WHERE binding_id=$1",
        )
        .bind(scope.binding_id)
        .fetch_one(&mut *a.tx)
        .await?;
        let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE binding_id=$1 AND tenant_id=$2 AND job_id=$3) AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE binding_id=$1 AND job_id=$3 AND (tenant_id<>$2 OR ledger_seq>$4))")
            .bind(scope.binding_id).bind(scope.tenant_id).bind(job).bind(fence.deletion_watermark).fetch_one(&mut *a.tx).await?;
        let closed = !ready && fence.mode == Mode::Off && fence.paused;
        if !valid || (!self.open && !closed) {
            return Err(jobs::Error::Denied);
        }
        let snapshot = a.snapshot;
        a.commit().await?;
        Ok(snapshot)
    }
    pub async fn verify(
        &self,
        scope: &Scope,
        fence: &Fence,
        job: Uuid,
        family: &str,
    ) -> Result<Observation> {
        let family = FAMILIES
            .iter()
            .find(|entry| **entry == family)
            .copied()
            .ok_or_else(|| fail("unknown", jobs::Error::Unavailable))?;
        let snapshot = self
            .guard(scope, fence, job)
            .await
            .map_err(|e| fail(family, e))?;
        let state = self
            .verify_leaf(scope, fence, job, family)
            .await
            .map_err(|e| fail(family, e))?;
        if self
            .guard(scope, fence, job)
            .await
            .map_err(|e| fail(family, e))?
            != snapshot
            && !self.open
        {
            return Err(fail(family, jobs::Error::Conflict));
        }
        Ok(Observation { family, state })
    }
    pub async fn reconcile_job(
        &self,
        scope: &Scope,
        fence: &Fence,
        job: Uuid,
    ) -> Result<Vec<Observation>> {
        tokio::time::timeout(
            Duration::from_secs(120),
            self.reconcile_inner(scope, fence, job),
        )
        .await
        .map_err(|_| fail("timeout", jobs::Error::Unavailable))?
    }
    async fn reconcile_inner(
        &self,
        scope: &Scope,
        fence: &Fence,
        job: Uuid,
    ) -> Result<Vec<Observation>> {
        for family in FAMILIES {
            // Verify first: graph and other maintenance leaves can otherwise
            // advance snapshots even when no copies need cleanup.
            let mut observation = self.verify(scope, fence, job, family).await?;
            for _ in 0..100 {
                if observation.state != State::Pending {
                    break;
                }
                if !self
                    .erase_leaf(scope, fence, job, family)
                    .await
                    .map_err(|e| fail(family, e))?
                {
                    break;
                }
                observation = self.verify(scope, fence, job, family).await?;
            }
            if observation.state == State::Pending {
                return Err(fail(family, jobs::Error::Unavailable));
            }
        }
        // Cleanup may invalidate another family's derived copies. Verify the
        // complete set again without mutations under a stable source snapshot.
        let snapshot = self
            .guard(scope, fence, job)
            .await
            .map_err(|e| fail("guard", e))?;
        let mut results = Vec::with_capacity(FAMILIES.len());
        for family in FAMILIES {
            let observation = self.verify(scope, fence, job, family).await?;
            if observation.state == State::Pending {
                return Err(fail(family, jobs::Error::Unavailable));
            }
            results.push(observation);
        }
        if self
            .guard(scope, fence, job)
            .await
            .map_err(|e| fail("guard", e))?
            != snapshot
            && !self.open
        {
            return Err(fail("guard", jobs::Error::Conflict));
        }
        results.sort_by_key(|entry| entry.family);
        Ok(results)
    }
}
