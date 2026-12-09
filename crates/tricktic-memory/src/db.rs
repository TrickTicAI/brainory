pub use sqlx::PgPool;
// 32 held provider guards plus admission, control and ordinary request headroom.
pub const PROVIDER_CALL_CEILING: u16 = 32;
pub const SERVICE_CONNECTIONS: u32 = 48;
pub const WORKER_CONNECTIONS: u32 = 40;
static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("../../migrations");
pub async fn connect_url(url: &str) -> anyhow::Result<PgPool> {
    use sqlx::ConnectOptions;
    let options = url
        .parse::<sqlx::postgres::PgConnectOptions>()
        .map_err(|_| anyhow::anyhow!("memory database configuration invalid"))?
        .application_name("tricktic-memory-api")
        .disable_statement_logging();
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(SERVICE_CONNECTIONS)
        // SQLx's pool acquisition event contains timing, never SQL/parameters.
        .acquire_slow_threshold(std::time::Duration::from_millis(250))
        .after_release(|connection, _| {
            Box::pin(async move {
                // SQLx 0.8 can lose track of a BEGIN cancelled before its
                // ReadyForQuery. A ping succeeds even in that open transaction.
                // End it before reuse. BEGIN avoids a warning on an idle session;
                // a session that cannot reset is discarded by the pool.
                use sqlx::Executor;
                connection.execute("BEGIN; ROLLBACK").await?;
                Ok(true)
            })
        })
        .connect_with(options)
        .await
        .map_err(|_| anyhow::anyhow!("memory database unavailable"))
}
pub async fn run_migrations(pool: &PgPool) -> anyhow::Result<()> {
    MIGRATOR
        .run(pool)
        .await
        .map_err(|_| anyhow::anyhow!("memory schema migration failed"))?;
    #[cfg(test)]
    test_support::terminal_fixture(pool).await?;
    Ok(())
}
/// EX-39: how many of this build's schema updates the database has, as
/// `(applied, total)`. Read-only; an empty database answers `(0, total)`.
/// `None` when this sign-in may not read the update history: an install whose
/// schema belongs to a separate migration role.
pub async fn schema_updates(pool: &PgPool) -> anyhow::Result<Option<(usize, usize)>> {
    let total = MIGRATOR
        .iter()
        .filter(|migration| !migration.migration_type.is_down_migration())
        .count();
    let unavailable = |_| anyhow::anyhow!("memory database unavailable");
    let (tracked, readable): (bool, bool) = sqlx::query_as(
        "SELECT to_regclass('_sqlx_migrations') IS NOT NULL,\
         COALESCE(has_table_privilege(to_regclass('_sqlx_migrations'),'SELECT'),true)",
    )
    .fetch_one(pool)
    .await
    .map_err(unavailable)?;
    if !tracked {
        return Ok(Some((0, total)));
    }
    if !readable {
        return Ok(None);
    }
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations WHERE success")
            .fetch_all(pool)
            .await
            .map_err(unavailable)?;
    let known = MIGRATOR
        .iter()
        .filter(|migration| {
            !migration.migration_type.is_down_migration() && applied.contains(&migration.version)
        })
        .count();
    Ok(Some((known, total)))
}
#[cfg(test)]
pub(crate) mod scratch;
#[cfg(test)]
pub(crate) mod test_support {
    pub(crate) async fn test_pool() -> Option<super::PgPool> {
        let url = std::env::var("REMOTE_SESSION_TEST_DATABASE_URL")
            .expect("disposable database required");
        let pool = super::connect_url(&url)
            .await
            .expect("disposable database unavailable");
        super::run_migrations(&pool).await.unwrap();
        Some(pool)
    }
    pub(super) async fn terminal_fixture(pool: &super::PgPool) -> anyhow::Result<()> {
        // Preserve the unchanged source pool-isolation test in every private
        // test database; terminal schema is absent in normal service builds.
        let mut tx = pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(54890123)")
            .execute(&mut *tx)
            .await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS sessions (id uuid PRIMARY KEY)")
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
    pub(crate) fn skip_in_runtime_role_pass() -> bool {
        false
    }
}
#[cfg(test)]
mod tests;
