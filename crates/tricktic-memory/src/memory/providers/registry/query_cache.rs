//! Positive query vectors only, bounded in process and scoped by a keyed digest.
//! Admission, model and fence checks still run before each hit. No query text,
//! failures, usage receipts or corpus-dependent selection is retained here.
//!
//! EX-298: the project and the global lookup of one prompt ask for the same
//! vector. They share it within one account, one purpose and one exact encoding
//! contract, also while the first call is still in flight. A lookup that waits
//! holds no reservation and no database connection.
use crate::memory::retrieval::provider::Embedding;
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};
use tokio::sync::{Mutex as Turn, OwnedMutexGuard};
const TTL: Duration = Duration::from_secs(30);
const CAPACITY: usize = 128;
pub(super) struct QueryCache {
    /// Digests cannot be compared with another process or read back.
    secret: memory_protocol::Uuid,
    entries: VecDeque<(String, Instant, Embedding)>,
    /// One turn per vector being requested. The caller holding it is asking the
    /// provider; when it ends in any way, the next caller looks again.
    turns: HashMap<String, Weak<Turn<()>>>,
}
impl Default for QueryCache {
    fn default() -> Self {
        Self {
            secret: memory_protocol::Uuid::new_v4(),
            entries: VecDeque::new(),
            turns: HashMap::new(),
        }
    }
}
impl QueryCache {
    pub fn secret(&self) -> memory_protocol::Uuid {
        self.secret
    }
    pub fn get(&mut self, key: &str) -> Option<Embedding> {
        self.entries.retain(|(_, at, _)| at.elapsed() < TTL);
        self.entries
            .iter()
            .find(|(k, _, _)| k == key)
            .map(|(_, _, e)| e.clone())
    }
    pub fn insert(&mut self, key: String, value: Embedding) {
        self.entries
            .retain(|(k, at, _)| k != &key && at.elapsed() < TTL);
        while self.entries.len() >= CAPACITY {
            self.entries.pop_front();
        }
        self.entries.push_back((key, Instant::now(), value));
    }
    /// The caller that asks keeps one reference; a waiting one keeps another.
    #[cfg(test)]
    pub fn waits(&self) -> bool {
        self.turns.values().any(|turn| turn.strong_count() > 1)
    }
    fn turn(&mut self, key: &str) -> Arc<Turn<()>> {
        if let Some(turn) = self.turns.get(key).and_then(Weak::upgrade) {
            return turn;
        }
        // Only live callers keep a turn, so the map is bounded by them.
        self.turns.retain(|_, turn| turn.strong_count() > 0);
        let turn = Arc::new(Turn::new(()));
        self.turns.insert(key.to_owned(), Arc::downgrade(&turn));
        turn
    }
}
/// The vector another lookup got, or this caller's turn to ask for it. Dropping
/// the turn (success, failure, timeout or a cancelled caller) passes it on.
pub(super) enum Shared {
    Ready(Embedding),
    Ask(Option<OwnedMutexGuard<()>>),
}
pub(super) async fn share(cache: &Mutex<QueryCache>, key: &str) -> Shared {
    let turn = match cache.lock() {
        Ok(mut cache) => match cache.get(key) {
            Some(value) => return Shared::Ready(value),
            None => cache.turn(key),
        },
        // Sharing is an economy. Without it every lookup asks for itself.
        Err(_) => return Shared::Ask(None),
    };
    let held = turn.lock_owned().await;
    match cache.lock().ok().and_then(|mut cache| cache.get(key)) {
        Some(value) => Shared::Ready(value),
        None => Shared::Ask(Some(held)),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use memory_protocol::memory::retrieval::ModelSpace;
    /// One poll without waiting; `None` while the future is pending.
    async fn now<T>(
        future: &mut std::pin::Pin<Box<impl std::future::Future<Output = T>>>,
    ) -> Option<T> {
        std::future::poll_fn(|cx| {
            std::task::Poll::Ready(match future.as_mut().poll(cx) {
                std::task::Poll::Ready(value) => Some(value),
                std::task::Poll::Pending => None,
            })
        })
        .await
    }
    fn embedding() -> Embedding {
        Embedding {
            space: ModelSpace {
                model: "fake".into(),
                revision: "1".into(),
                dimensions: 2,
                normalization: "unit".into(),
                query_encoding: "query".into(),
                document_encoding: "document".into(),
                assignment_revision: 1,
            },
            vector: vec![1.0, 0.0],
        }
    }
    #[test]
    fn positive_cache_expires_and_evicts_without_refreshing_age_on_read() {
        let mut cache = QueryCache::default();
        cache.insert("first".into(), embedding());
        assert!(cache.get("other").is_none());
        assert!(cache.get("first").is_some());
        cache.entries[0].1 = Instant::now() - TTL;
        assert!(cache.get("first").is_none());
        for n in 0..=CAPACITY {
            cache.insert(n.to_string(), embedding());
        }
        assert_eq!(cache.entries.len(), CAPACITY);
        assert!(cache.get("0").is_none());
        assert!(cache.get(&CAPACITY.to_string()).is_some());
    }
    #[tokio::test]
    async fn a_turn_passes_on_when_its_caller_ends_and_leaves_nothing_behind() {
        let cache = Mutex::new(QueryCache::default());
        let Shared::Ask(first) = share(&cache, "one").await else {
            panic!("an empty cache has no vector");
        };
        let mut second = Box::pin(share(&cache, "one"));
        assert!(now(&mut second).await.is_none(), "one call at a time");
        assert!(
            matches!(share(&cache, "two").await, Shared::Ask(Some(_))),
            "another vector never waits"
        );
        drop(first); // A cancelled caller stored nothing.
        let Shared::Ask(turn) = second.await else {
            panic!("the next caller asks for itself");
        };
        let mut third = Box::pin(share(&cache, "one"));
        assert!(now(&mut third).await.is_none());
        cache.lock().unwrap().insert("one".into(), embedding());
        drop(turn);
        assert!(matches!(third.await, Shared::Ready(_)));
        drop(cache.lock().unwrap().turn("three"));
        assert_eq!(cache.lock().unwrap().turns.len(), 1, "only the last turn");
    }
}
