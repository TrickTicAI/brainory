//! Independent resource limits; never accepts the terminal AppState pool.
use super::*;
use std::time::Duration;
mod learning;
mod profile;
pub(super) mod runner;
pub use learning::{learning_registry, learning_registry_with_context};
pub use profile::{
    configured_registry, configured_registry_with_context, connect_learning, connect_learning_with,
    repository_custody, search_only_providers,
};
pub async fn connect(database_url: &str) -> Result<Worker> {
    connect_with(database_url, false).await
}
/// `serving` selects real operator-enabled bindings instead of owned fixtures.
pub async fn connect_with(database_url: &str, serving: bool) -> Result<Worker> {
    let pool = connect_pool(database_url).await?;
    let context = authority(pool, serving);
    let mut registry = registry::Registry::for_context(context.clone());
    processing::register(&mut registry);
    reindex::register(&mut registry);
    bind_references(&mut registry)?;
    Ok(Worker::with_context(context, registry)?.with_safety(
        crate::memory::safety::Settings::from_env(Some(database_url), None),
    ))
}
/// EX-67: run reference refreshes when the host configured checkouts
/// (`TRICKTIC_MEMORY_REFERENCE_CHECKOUTS`); without it none are registered.
pub(crate) fn bind_references(registry: &mut registry::Registry) -> Result<()> {
    use crate::memory::reference::checkouts;
    match checkouts::Checkouts::from_env().map_err(|_| Error::Invalid)? {
        Some(c) => checkouts::register(registry, c),
        None => Ok(()),
    }
}
fn authority(pool: PgPool, serving: bool) -> RuntimeAuthority {
    if serving {
        RuntimeAuthority::serving(pool)
    } else {
        RuntimeAuthority::owned_fixture(pool)
    }
}
pub(crate) async fn connect_pool(database_url: &str) -> Result<PgPool> {
    use sqlx::ConnectOptions;
    let options = database_url
        .parse::<sqlx::postgres::PgConnectOptions>()?
        .disable_statement_logging();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(crate::db::WORKER_CONNECTIONS)
        .acquire_slow_threshold(Duration::from_millis(250))
        .min_connections(0)
        .acquire_timeout(Duration::from_secs(2))
        .after_connect(|c, _| {
            Box::pin(async move {
                sqlx::query("SET application_name='tricktic-memory-worker'")
                    .execute(&mut *c)
                    .await?;
                sqlx::query("SET statement_timeout='5s'")
                    .execute(&mut *c)
                    .await?;
                sqlx::query("SET lock_timeout='1s'")
                    .execute(&mut *c)
                    .await?;
                Ok(())
            })
        })
        .connect_with(options)
        .await?;
    Ok(pool)
}

pub async fn run(worker: Worker) -> Result<()> {
    if !worker.context.enabled() {
        return Err(Error::Unavailable);
    }
    // Four execution slots and bounded schedule dispatchers. DB leases enforce
    // the global job ceiling across processes; neither task set grows.
    let mut set = tokio::task::JoinSet::new();
    let instance = Uuid::new_v4();
    let heartbeat = worker.pool.clone();
    let stats = std::sync::Arc::new(runner::Stats::default());
    let counters = stats.clone();
    set.spawn(async move {
        let mut window=std::time::Instant::now();
        let mut previous=[0;3];
        loop {
            // A transient database/pool failure makes runtime health stale;
            // it must not restart otherwise healthy in-flight job runners.
            let healthy = beat(&heartbeat, instance).await.is_ok();
            tracing::debug!(target: "memory_resources", component = "worker", healthy,
                pool_size = heartbeat.size(), pool_idle = heartbeat.num_idle(), "pool snapshot");
            if window.elapsed()>=Duration::from_secs(60) {
                let current=counters.snapshot();
                tracing::info!(target: "memory_resources", component="worker",
                    polls=current[0]-previous[0], steps=current[1]-previous[1], errors=current[2]-previous[2],
                    window_seconds=window.elapsed().as_secs_f64(),pool_size=heartbeat.size(),pool_idle=heartbeat.num_idle(),"runner window");
                previous=current;
                window=std::time::Instant::now();
            }
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
    });
    let jobs = worker.clone();
    set.spawn(async move {
        let _ = runner::run(jobs, runner::Mode::configured(), stats).await;
    });
    // Alarm persistence must not wait for daily snapshots or provider work.
    let alarms = worker.context.clone();
    set.spawn(async move {
        loop {
            let _ = crate::memory::service::alarms_due_at(&alarms, time::OffsetDateTime::now_utc())
                .await;
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    });
    // CLI maintenance alarms must not wait for daily/provider-backed quality
    // work, or for the maintenance task whose absence they are detecting.
    let cli_health = worker.context.clone();
    set.spawn(async move {
        loop {
            let _ = crate::memory::quality::Quality::refresh_managed_cli_alarms(&cli_health).await;
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    });
    // Numeric daily scores must not wait behind provider-backed quality work.
    let snapshots = worker.clone();
    set.spawn(async move {
        loop {
            let _ = crate::memory::service::snapshot_due(&snapshots.context).await;
            // EX-65: a pause with an end lifts when it ends.
            let _ = crate::memory::service::release_due(&snapshots.context).await;
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    });
    // EX-63: backups, restore proofs, exports and erasures. A dump or a
    // restore runs for minutes; it never holds up learning or scheduling.
    if let Some(settings) = worker.safety.clone() {
        let safety = worker.context.clone();
        set.spawn(async move {
            loop {
                if !crate::memory::service::safety_due(&safety, settings.clone()).await {
                    tokio::time::sleep(Duration::from_secs(15)).await;
                }
            }
        });
    }
    // Saves have their own dispatcher: a slow/erroring background tick must
    // never prevent their admission. Each tick and runner remains bounded.
    let saves = worker.clone();
    set.spawn(async move {
        loop {
            let _ = saves.dispatch_saves().await;
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
    });
    let schedules = worker.clone();
    set.spawn(async move {
        loop {
            let _ = schedules.dispatch_background().await;
            let _ = crate::memory::quality::Quality::run_due(&schedules.context).await;
            // EX-18: every binding follows its account's model defaults.
            let _ =
                crate::memory::providers::registry::defaults::reconcile(&schedules.context).await;
            // EX-31: account-wide re-index runs advance one bounded batch.
            let _ = schedules.registry.tick().await;
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    });
    let result = tokio::select! {
        signal=tokio::signal::ctrl_c()=>signal.map_err(|_| Error::Unavailable),
        _=set.join_next()=>Err(Error::Unavailable),
    };
    set.abort_all();
    while set.join_next().await.is_some() {}
    let _ = sqlx::query("DELETE FROM memory_runtime_heartbeats WHERE instance_id=$1")
        .bind(instance)
        .execute(&worker.pool)
        .await;
    // In-flight generations expire durably; no success is synthesized on exit.
    worker.pool.close().await;
    result
}

/// Separate from job completion: a live scheduler is not successful capture.
pub(crate) async fn beat(pool: &PgPool, instance: Uuid) -> Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "DELETE FROM memory_runtime_heartbeats WHERE last_seen<clock_timestamp()-interval '1 day'",
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO memory_runtime_heartbeats(instance_id,component) VALUES($1,'worker') ON CONFLICT(instance_id) DO UPDATE SET last_seen=clock_timestamp()")
        .bind(instance).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}
