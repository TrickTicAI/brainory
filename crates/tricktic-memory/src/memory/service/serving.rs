//! Operator-only binding enablement for `serving` mode. A real (non-fixture)
//! binding serves only after this command; the policy epoch advances on every
//! change so clients renegotiate their Fence. Fixture bindings are never touched.
use memory_protocol::Uuid;
use sqlx::PgPool;

/// Opens a closed real binding: `learn` (recall and capture) or `read_only`.
pub async fn enable<'e>(
    pool: impl sqlx::PgExecutor<'e>,
    binding: Uuid,
    read_only: bool,
) -> Result<String, sqlx::Error> {
    let mode = if read_only { "read_only" } else { "learn" };
    sqlx::query_scalar("UPDATE memory_item_store_state s SET policy_epochs[1]=s.policy_epochs[1]+1,mode=$2,paused=false,restore_ready=true FROM memory_facade_bindings b WHERE s.binding_id=$1 AND b.id=s.binding_id AND b.revoked_at IS NULL AND NOT s.fixture_only RETURNING s.mode")
        .bind(binding)
        .bind(mode)
        .fetch_optional(pool)
        .await?
        .ok_or(sqlx::Error::RowNotFound)
}

/// Readies a closed real binding for `memory-migrate` in serving mode: it stays
/// off and paused, so recall and capture remain refused until `enable`.
pub async fn prepare_import(pool: &PgPool, binding: Uuid) -> Result<String, sqlx::Error> {
    sqlx::query_scalar("UPDATE memory_item_store_state s SET policy_epochs[1]=s.policy_epochs[1]+1,mode='off',paused=true,restore_ready=true FROM memory_facade_bindings b WHERE s.binding_id=$1 AND b.id=s.binding_id AND b.revoked_at IS NULL AND NOT s.fixture_only RETURNING s.mode")
        .bind(binding)
        .fetch_optional(pool)
        .await?
        .ok_or(sqlx::Error::RowNotFound)
}

/// Closes a real binding again: off, paused and not restore-ready.
pub async fn disable(pool: &PgPool, binding: Uuid) -> Result<String, sqlx::Error> {
    sqlx::query_scalar("UPDATE memory_item_store_state SET policy_epochs[1]=policy_epochs[1]+1,mode='off',paused=true,restore_ready=false WHERE binding_id=$1 AND NOT fixture_only RETURNING mode")
        .bind(binding)
        .fetch_optional(pool)
        .await?
        .ok_or(sqlx::Error::RowNotFound)
}
