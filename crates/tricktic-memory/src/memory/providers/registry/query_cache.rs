//! Positive query vectors only, bounded in process and scoped by a keyed digest.
//! Admission, model and fence checks still run before each hit. No query text,
//! failures, usage receipts or corpus-dependent selection is retained here.
use crate::memory::retrieval::provider::Embedding;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
const TTL: Duration = Duration::from_secs(30);
const CAPACITY: usize = 128;
#[derive(Default)]
pub(super) struct QueryCache {
    entries: VecDeque<(String, Instant, Embedding)>,
}
impl QueryCache {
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
}
#[cfg(test)]
mod tests {
    use super::*;
    use memory_protocol::memory::retrieval::ModelSpace;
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
}
