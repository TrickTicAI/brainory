//! Composition for the isolated, single-deletion fixture drill only.
//! External backups, downloaded bundles, host files and provider retention are
//! not local database families and are never acknowledged by this helper.
use super::{
    diagnostic::{self, At},
    Ledger, Principal,
};
use anyhow::{bail, Result};
use memory_protocol::memory::Mode;
use serde::Serialize;
use sqlx::PgPool;
use std::time::Duration;
use tricktic_memory::memory::{
    recovery::local_families::{LocalFamilies, State},
    store::items::ItemStore,
};

#[derive(Debug, Serialize)]
pub(super) struct FamilyResult {
    pub family: &'static str,
    pub disposition: &'static str,
}

/// Independently held fixture identity/head have already been checked by main.
/// Recheck the real database fence around bounded cleanup. The helper never
/// creates grants, changes selection, invokes models or opens restore_ready.
pub(super) async fn clean(
    pool: &PgPool,
    store: &ItemStore,
    principal: &Principal,
    ledger: &Ledger,
) -> Result<Vec<FamilyResult>> {
    tokio::time::timeout(
        Duration::from_secs(120),
        clean_inner(pool, store, principal, ledger),
    )
    .await
    .map_err(|_| anyhow::anyhow!("fixture local-family cleanup timed out"))
    .at("cleanup_timeout")?
}

async fn inactive(pool: &PgPool, p: &Principal, ledger: &Ledger) -> Result<()> {
    if p.scope.upstream_owner_id != "user_migrate_fixture"
        || p.fence.mode != Mode::Off
        || !p.fence.paused
        || p.fence.deletion_watermark != ledger.sequence
    {
        bail!("inactive fixture scope required");
    }
    let valid: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM memory_item_store_state s JOIN memory_facade_bindings b ON b.id=s.binding_id \
         WHERE s.binding_id=$1 AND b.account_id=$2 AND s.fixture_only AND NOT s.restore_ready \
         AND s.mode='off' AND s.paused AND s.policy_epochs=$3 AND s.permission_revision=$4 AND s.deletion_watermark=$5) \
         AND EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$2 AND binding_id=$1 AND job_id=$6 AND ledger_seq=$5 AND lineage_id=$7) \
         AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE binding_id=$1 AND (tenant_id<>$2 OR job_id<>$6 OR ledger_seq<>$5 OR lineage_id<>$7))",
    )
    .bind(p.scope.binding_id).bind(p.scope.tenant_id).bind(&p.fence.policy_epochs)
    .bind(p.fence.permission_revision).bind(ledger.sequence).bind(ledger.job).bind(ledger.lineage)
    .fetch_one(pool).await.at("cleanup_state")?;
    if !valid {
        bail!("fixture restore fence changed");
    }
    Ok(())
}

async fn clean_inner(
    pool: &PgPool,
    store: &ItemStore,
    p: &Principal,
    ledger: &Ledger,
) -> Result<Vec<FamilyResult>> {
    inactive(pool, p, ledger).await.at("cleanup_state")?;
    let mut results: Vec<FamilyResult> = LocalFamilies::fixture(pool.clone())
        .reconcile_job(&p.scope, &p.fence, ledger.job)
        .await
        .map_err(|error| diagnostic::failed(error.stage()))?
        .into_iter()
        .map(|entry| FamilyResult {
            family: entry.family,
            disposition: match entry.state {
                State::Absent => "verified_absent",
                State::NoSelectedClients => "no_selected_database_clients",
                State::Pending => "pending",
            },
        })
        .collect();
    inactive(pool, p, ledger).await.at("cleanup_state")?;
    // This final scoped leaf call also checks current grant/authority identity;
    // matching state fields alone is not permission to acknowledge a cleanup.
    if !store
        .verify_absent(&p.scope, &p.fence, ledger.job)
        .await
        .at("cleanup_final")?
    {
        bail!("fixture final scope or item closure changed");
    }
    results.sort_by_key(|r| r.family);
    if results.len() != 17
        || results
            .windows(2)
            .any(|pair| pair[0].family == pair[1].family)
    {
        bail!("fixture local-family registry incomplete");
    }
    Ok(results)
}
