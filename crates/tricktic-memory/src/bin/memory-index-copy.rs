//! EX-274: index a disposable restored copy before it is scored, so memories
//! saved on the copy (a backfill, for example) have vectors as they would on
//! the live service once its worker ran.
//!
//! Only the re-index job runs, with only the release's Search and Ranking
//! providers: no Writer, Judge, quality, feedback, backup, export or managed
//! tool work. It refuses any database that is not an attested scratch copy.
//! Prints counts only.
//!
//! Inherit the container and both database variables from with-test-database.py.
//! Set
//! TRICKTIC_MEMORY_WORKER_PROFILE (for the custody key that opens the copy's
//! search credentials); optionally TRICKTIC_PROVIDER_TAPE=record:<file> or
//! replay:<file>. Arguments: the most seconds to run (default 1800).
use std::time::{Duration, Instant};
use tricktic_memory::memory::{
    jobs::{self, reindex, startup},
    runtime_authority::RuntimeAuthority,
    store::items::AuthoritySelection,
};

const MISSING: &str = "SELECT count(*) FILTER (WHERE true) AS items,
    count(*) FILTER (WHERE v.payload#>>'{metadata,source}'='owner_correction') AS corrections
    FROM memory_item_versions v
    JOIN memory_embedding_reads r ON r.binding_id=v.binding_id
    JOIN memory_embedding_spaces e ON e.id=r.space_id AND e.binding_id=r.binding_id AND e.state='ready'
    WHERE v.is_latest AND v.status='active' AND v.payload IS NOT NULL AND v.recorded_until IS NULL
    AND NOT EXISTS (SELECT 1 FROM memory_retrieval_vectors x WHERE x.tenant_id=v.tenant_id
        AND x.item_id=v.id AND x.item_revision=v.revision AND x.model_space=e.model_space)";

async fn missing(pool: &sqlx::PgPool) -> anyhow::Result<(i64, i64)> {
    Ok(sqlx::query_as(MISSING).fetch_one(pool).await?)
}

// Accept only the exact address emitted by with-test-database.py. No
// query-string or environment overrides of the target or server marker.
fn fixture(url: &str, expected: &str, container: &str) -> bool {
    url == expected
        && regex::Regex::new(
            r"^postgres://memory_test:[a-f0-9]{64}@127\.0\.0\.1:[0-9]{1,5}/memory_test$",
        )
        .unwrap()
        .is_match(url)
        && regex::Regex::new(r"^tricktic-mem-test-[a-f0-9]{16}$")
            .unwrap()
            .is_match(container)
}

async fn scratch_pool(url: &str) -> anyhow::Result<sqlx::PgPool> {
    use sqlx::ConnectOptions;
    let container = std::env::var("TRICKTIC_TEST_CONTAINER").unwrap_or_default();
    let expected = std::env::var("REMOTE_SESSION_TEST_DATABASE_URL").unwrap_or_default();
    anyhow::ensure!(
        fixture(url, &expected, &container)
            && std::env::var_os("PGOPTIONS").is_none()
            && std::env::var_os("PGHOSTADDR").is_none(),
        "attested scratch copy required"
    );
    let options = url
        .parse::<sqlx::postgres::PgConnectOptions>()
        .map_err(|_| anyhow::anyhow!("invalid fixture"))?
        .disable_statement_logging();
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(tricktic_memory::db::SERVICE_CONNECTIONS)
        .after_connect(move |conn, _| {
            let name = container.clone();
            Box::pin(async move {
                let ok: bool = sqlx::query_scalar(
                    "SELECT current_database()='memory_test' AND current_user='memory_test'
                    AND current_setting('tricktic.scratch_container',true) IS NOT DISTINCT FROM $1",
                )
                .bind(name)
                .fetch_one(conn)
                .await?;
                if !ok {
                    return Err(sqlx::Error::Protocol("wrong scratch server".into()));
                }
                Ok(())
            })
        })
        .connect_with(options)
        .await
        .map_err(|_| anyhow::anyhow!("attested scratch store unavailable"))
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> anyhow::Result<()> {
    let limit = std::env::args()
        .nth(1)
        .map(|s| s.parse::<u64>())
        .transpose()?
        .unwrap_or(1800);
    let url = std::env::var("TRICKTIC_MEMORY_DATABASE_URL")?;
    let profile = std::env::var_os("TRICKTIC_MEMORY_WORKER_PROFILE")
        .ok_or_else(|| anyhow::anyhow!("worker profile missing"))?;
    let pool = scratch_pool(&url).await?;
    // EX-187 recordings work here as in the service: a rerun on the same
    // copy embeds from the file and sends nothing.
    use tricktic_memory::memory::providers::registry::tape;
    tape::configure(std::env::var(tape::VARIABLE).ok().as_deref(), &url)?;
    let context = RuntimeAuthority::serving(pool.clone());
    let providers = startup::search_only_providers(context.clone(), profile.as_ref())
        .map_err(|_| anyhow::anyhow!("search providers unavailable"))?;
    let indexer = reindex::Reindex::with_context(context.clone(), providers)
        .map_err(|_| anyhow::anyhow!("re-index unavailable"))?;
    let mut registry = jobs::registry::Registry::default();
    reindex::register_with(&mut registry, indexer.clone())
        .map_err(|_| anyhow::anyhow!("re-index registration failed"))?;
    // The same composition as the settings fixture's re-index-only worker.
    let worker = jobs::Worker::new(pool.clone(), AuthoritySelection::Serving, registry);
    let start = Instant::now();
    let first = missing(&pool).await?;
    println!(
        "{}",
        serde_json::json!({"phase":"start","missing":first.0,"corrections_missing":first.1})
    );
    let mut runners = tokio::task::JoinSet::new();
    for _ in 0..4 {
        let worker = worker.clone();
        runners.spawn(async move {
            loop {
                if !matches!(worker.run_one().await, Ok(true)) {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        });
    }
    // Done when nothing changed for a minute: the remaining items are ones the
    // indexer does not admit (excluded, sensitive or over quota), as on live.
    let (mut last, mut stable, mut errors) = (first, Instant::now(), 0u64);
    while start.elapsed() < Duration::from_secs(limit) {
        if indexer.advance_continuous().await.is_err() {
            errors += 1;
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
        let now = missing(&pool).await?;
        if now != last {
            last = now;
            stable = Instant::now();
        } else if stable.elapsed() >= Duration::from_secs(60) {
            break;
        }
    }
    runners.abort_all();
    println!(
        "{}",
        serde_json::json!({"phase":"end","missing":last.0,"corrections_missing":last.1,
            "seconds":start.elapsed().as_secs(),"tick_errors":errors,
            "complete":start.elapsed() < Duration::from_secs(limit)})
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn index_copy_requires_the_launchers_exact_fixture() {
        let target = std::env::var("REMOTE_SESSION_TEST_DATABASE_URL").unwrap();
        let name = std::env::var("TRICKTIC_TEST_CONTAINER").unwrap();
        assert!(scratch_pool(&target).await.is_ok());
        assert!(!fixture(&target, "", &name));
        assert!(!fixture(&target, &target, "tricktic-mem-test-wrong"));
        for bad in [
            target.replace("127.0.0.1", "example.invalid"),
            target.replace("/memory_test", "/wrong"),
            format!("{target}?options=anything"),
        ] {
            assert!(!fixture(&bad, &bad, &name));
        }
    }
}
