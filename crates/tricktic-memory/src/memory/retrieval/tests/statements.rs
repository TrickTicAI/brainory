//! Which statements a piece of work asks, from the driver's own log. Opening and
//! closing a transaction and settings are left out, as in the speed limits.
use std::sync::{Arc, Mutex};
use tracing::{field::Visit, span, Event, Level, Metadata, Subscriber};

/// A pool on the shared test database that logs every statement.
pub(crate) async fn pool() -> sqlx::PgPool {
    use sqlx::ConnectOptions;
    use tracing::log::LevelFilter;
    // Migrates the database, once for every test.
    let migrated = crate::db::test_support::test_pool().await.unwrap();
    let options = (*migrated.connect_options())
        .clone()
        .log_statements(LevelFilter::Debug)
        // The shared pool calls every statement slow, and logs no slow ones.
        .log_slow_statements(LevelFilter::Off, std::time::Duration::MAX);
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(8)
        .connect_with(options)
        .await
        .unwrap()
}

#[derive(Clone, Default)]
struct Asked(Arc<Mutex<Vec<String>>>);
struct Summary(String);
impl Visit for Summary {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "summary" {
            self.0 = value.into();
        }
    }
    fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
}
impl Subscriber for Asked {
    fn enabled(&self, m: &Metadata<'_>) -> bool {
        m.target() == "sqlx::query" && *m.level() <= Level::DEBUG
    }
    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }
    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn event(&self, event: &Event<'_>) {
        let mut summary = Summary(String::new());
        event.record(&mut summary);
        let first = summary.0.split_whitespace().next().unwrap_or("");
        if !["BEGIN", "BEGIN;", "COMMIT", "ROLLBACK", "SET"].contains(&first) {
            self.0.lock().unwrap().push(summary.0);
        }
    }
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
}

/// The result and the beginning of each statement asked meanwhile.
pub(crate) async fn during<T>(work: impl std::future::Future<Output = T>) -> (T, Vec<String>) {
    use tracing::instrument::WithSubscriber;
    let asked = Asked::default();
    let result = work.with_subscriber(asked.clone()).await;
    let asked = asked.0.lock().unwrap().clone();
    (result, asked)
}
