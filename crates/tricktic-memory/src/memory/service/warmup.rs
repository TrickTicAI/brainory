//! EX-187: warm-up before the service takes its first lookup.
//!
//! A lookup after a start used to open its own database connections and look
//! up its provider's address and connection on the way. The service now does
//! that once before it listens: it opens connections, reads the memory tables
//! a lookup reads first, and prepares the pinned client of each configured
//! embedding and rerank endpoint. Nothing is sent to a provider and nothing is
//! written. Warm-up is bounded and never stops the service from starting.
use crate::memory::providers::registry::adapters;
use memory_protocol::memory::providers::Model;
use serde_json::{json, Value};
use sqlx::PgPool;
use std::time::{Duration, Instant};

/// Connections opened before the first lookup: a task start and its owner
/// rules, several agents at once.
pub const CONNECTIONS: u32 = 8;
const BOUND: Duration = Duration::from_secs(5);

pub async fn warm_up(pool: &PgPool) -> Value {
    let started = Instant::now();
    let deadline = tokio::time::Instant::now() + BOUND;
    let connections = tokio::time::timeout_at(deadline, connections(pool))
        .await
        .unwrap_or(0);
    let tables = tokio::time::timeout_at(deadline, tables(pool))
        .await
        .unwrap_or(false);
    let providers = tokio::time::timeout_at(deadline, providers(pool))
        .await
        .unwrap_or((0, 0));
    json!({"connections":connections,"tables":tables,"provider_endpoints":providers.0,
        "provider_clients":providers.1,"ms":started.elapsed().as_millis() as u64})
}

async fn connections(pool: &PgPool) -> u32 {
    let wanted = CONNECTIONS.min(pool.options().get_max_connections());
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..wanted {
        let pool = pool.clone();
        tasks.spawn(async move {
            let mut c = pool.acquire().await.ok()?;
            sqlx::query("SELECT 1").execute(&mut *c).await.ok()?;
            Some(c)
        });
    }
    let mut opened = Vec::new();
    while let Some(done) = tasks.join_next().await {
        opened.push(done.ok().flatten());
    }
    opened.into_iter().flatten().count() as u32
}

async fn tables(pool: &PgPool) -> bool {
    // Counts only: the rows a lookup's candidate search reads first.
    sqlx::query("SELECT (SELECT count(*) FROM memory_item_versions WHERE is_latest AND status='active'),(SELECT count(*) FROM memory_facade_bindings)")
        .execute(pool)
        .await
        .is_ok()
}

async fn providers(pool: &PgPool) -> (usize, usize) {
    let rows: Vec<Value> = sqlx::query_scalar("SELECT DISTINCT active->'selection' FROM memory_provider_assignments WHERE surface IN ('memory.embedding','memory.rerank') AND active->>'state'='model'")
        .fetch_all(pool)
        .await
        .unwrap_or_default();
    let mut endpoints: Vec<Model> = rows
        .into_iter()
        .filter_map(|v| serde_json::from_value::<Model>(v).ok())
        .collect();
    endpoints.sort_by(|a, b| a.endpoint.cmp(&b.endpoint));
    endpoints.dedup_by(|a, b| a.endpoint == b.endpoint && a.placement == b.placement);
    let count = endpoints.len();
    let mut tasks = tokio::task::JoinSet::new();
    for model in endpoints {
        tasks.spawn(async move { adapters::recall_client(&model).await.is_ok() });
    }
    let mut ready = 0;
    while let Some(done) = tasks.join_next().await {
        ready += usize::from(done.unwrap_or(false));
    }
    (count, ready)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn warm_up_opens_connections_before_the_first_lookup_and_sends_nothing() {
        let (pool, _scratch) = crate::db::scratch::ScratchDatabase::migrated("warmup").await;
        let report = warm_up(&pool).await;
        assert_eq!(
            report["connections"],
            CONNECTIONS.min(pool.options().get_max_connections())
        );
        assert_eq!(report["tables"], true);
        // A fresh install has no configured endpoint: nothing to prepare.
        assert_eq!(report["provider_endpoints"], 0);
        // Open connections, whether already back in the idle list or still on
        // their way there: a drop returns a connection in the background.
        assert!(
            pool.size() >= CONNECTIONS.min(pool.options().get_max_connections()),
            "connections stay open for lookups"
        );
        let usage: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_provider_usage")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(usage, 0);
    }

    #[tokio::test]
    async fn warm_up_on_an_unreachable_database_reports_nothing_and_returns() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(200))
            .connect_lazy("postgres://nobody:none@127.0.0.1:1/none")
            .unwrap();
        let report = warm_up(&pool).await;
        assert_eq!(report["connections"], 0);
        assert_eq!(report["tables"], false);
    }
}
