//! Provider-reported model lists and prices (EX-32, ADR 0001). Nothing here
//! selects a model or admits a call: adapters read the last known list to
//! decide what they accept. A listed price is shown and estimates a cost; no
//! call needs one (ADR 0005).
use super::credentials::Material;
use memory_protocol::Uuid;
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, RwLock,
    },
    time::{Duration, Instant},
};
pub mod openrouter;
#[cfg(test)]
pub(crate) mod tests;

/// A successful price list is fetched again after this long.
const REFRESH: Duration = Duration::from_secs(6 * 3600);
/// A failed fetch is retried no sooner than this.
const RETRY: Duration = Duration::from_secs(300);
/// One account's model list is reused for this long.
pub const ACCOUNT_CACHE: Duration = Duration::from_secs(300);
const ACCOUNT_CACHE_ENTRIES: usize = 256;

/// Provider list price in micro-USD per million tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Price {
    pub input_microusd_per_million_tokens: u64,
    pub output_microusd_per_million_tokens: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Generation,
    Embedding,
}
/// One model as its provider lists it. `price` is `None` when the provider
/// reports no plain per-token price; the model runs all the same.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub kind: Kind,
    pub model: String,
    pub revision: String,
    pub name: String,
    pub structured_output: bool,
    pub price: Option<Price>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unlisted {
    Credentials,
    Unavailable,
}
/// One provider's lists. Fetches are bounded GETs through the pinned client;
/// they send no memory content.
#[async_trait::async_trait]
pub trait Source: Send + Sync {
    /// The account credential provider whose key lists an account's models.
    fn credential(&self) -> &'static str;
    /// The provider's public price list.
    async fn prices(&self) -> Result<Vec<Listed>, Unlisted>;
    /// The models this account can use right now.
    async fn account(&self, key: &Material) -> Result<Vec<Listed>, Unlisted>;
    /// The source reads the account's credential from custody itself,
    /// because the provider renews it during a run (a subscription login).
    /// Its list is then asked for with an empty key, and the caller must not
    /// hold the stored credential while it waits.
    fn reads_custody(&self) -> bool {
        false
    }
    /// The models this account can use right now, for a source that needs to
    /// know whose account it is.
    async fn account_of(&self, _tenant: Uuid, key: &Material) -> Result<Vec<Listed>, Unlisted> {
        self.account(key).await
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Fetched from the provider within the cache window.
    Listed,
    /// The provider could not be reached; this is the last list it returned.
    Stale,
    /// The provider refused the account key.
    Credentials,
    /// The provider could not be reached and no earlier list is held.
    Unavailable,
}
#[derive(Clone, Debug)]
pub struct Listing {
    pub state: State,
    pub models: Vec<Listed>,
    pub listed_at: Option<time::OffsetDateTime>,
}
struct Account {
    /// `None` once a later fetch failed: the list is kept but no longer fresh.
    fetched: Option<Instant>,
    listed_at: time::OffsetDateTime,
    models: Vec<Listed>,
}
#[derive(Default)]
struct Refresh {
    attempted: Option<Instant>,
    succeeded: Option<Instant>,
}
struct Inner {
    sources: BTreeMap<String, Arc<dyn Source>>,
    listed: RwLock<BTreeMap<(String, String), Listed>>,
    refresh: Mutex<Refresh>,
    refreshing: AtomicBool,
    accounts: Mutex<BTreeMap<(Uuid, String), Account>>,
    /// What the last `account` call answered, for readers that must not wait
    /// for a provider (EX-249).
    answered: Mutex<BTreeMap<(Uuid, String), Listing>>,
}
/// Process-wide last known lists. Entries are replaced by newer ones and never
/// expire: a model the provider stopped listing keeps its last price until the
/// provider itself refuses the call.
#[derive(Clone)]
pub struct Book(Arc<Inner>);
impl Book {
    pub fn new(sources: BTreeMap<String, Arc<dyn Source>>) -> Self {
        Self(Arc::new(Inner {
            sources,
            listed: RwLock::default(),
            refresh: Mutex::default(),
            refreshing: AtomicBool::new(false),
            accounts: Mutex::default(),
            answered: Mutex::default(),
        }))
    }
    pub fn listed(&self, source: &str, model: &str) -> Option<Listed> {
        self.0
            .listed
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(source.to_owned(), model.to_owned()))
            .cloned()
    }
    pub fn all(&self, source: &str) -> Vec<Listed> {
        self.0
            .listed
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|((s, _), _)| s == source)
            .map(|(_, v)| v.clone())
            .collect()
    }
    pub fn credential(&self, source: &str) -> Option<&'static str> {
        self.0.sources.get(source).map(|s| s.credential())
    }
    pub fn reads_custody(&self, source: &str) -> bool {
        self.0
            .sources
            .get(source)
            .is_some_and(|s| s.reads_custody())
    }
    fn record(&self, source: &str, models: &[Listed]) {
        let mut listed = self.0.listed.write().unwrap_or_else(|e| e.into_inner());
        for m in models {
            listed.insert((source.to_owned(), m.model.clone()), m.clone());
        }
    }
    /// Fetches every source's price list. A failed source keeps its last list.
    pub async fn refresh(&self) -> bool {
        if self.0.refreshing.swap(true, Ordering::SeqCst) {
            return false;
        }
        self.0
            .refresh
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .attempted = Some(Instant::now());
        let mut complete = true;
        for (id, source) in &self.0.sources {
            match source.prices().await {
                Ok(models) => self.record(id, &models),
                Err(_) => complete = false,
            }
        }
        if complete {
            self.0
                .refresh
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .succeeded = Some(Instant::now());
        }
        self.0.refreshing.store(false, Ordering::SeqCst);
        complete
    }
    /// Keeps prices current without a timer. The first use fetches the list;
    /// later uses refetch it in the background once it is due. `wait` holds
    /// the caller for the first fetch only, never for a refresh.
    pub async fn ready(&self, wait: bool) {
        let (first, due) = {
            let r = self.0.refresh.lock().unwrap_or_else(|e| e.into_inner());
            let due = match (r.attempted, r.succeeded) {
                (None, _) => true,
                (Some(a), Some(s)) if s >= a => s.elapsed() >= REFRESH,
                (Some(a), _) => a.elapsed() >= RETRY,
            };
            (r.attempted.is_none(), due)
        };
        if !due || self.0.sources.is_empty() {
            return;
        }
        if first && wait {
            self.refresh().await;
        } else if !self.0.refreshing.load(Ordering::SeqCst) {
            let book = self.clone();
            tokio::spawn(async move {
                book.refresh().await;
            });
        }
    }
    /// The models one account can use now, reused for `ACCOUNT_CACHE`. This
    /// may ask the provider, so no caller holds a database transaction.
    pub async fn account(
        &self,
        tenant: Uuid,
        source: &str,
        key: &Material,
        force: bool,
    ) -> Listing {
        let listing = self.fetch(tenant, source, key, force).await;
        let mut answered = self.0.answered.lock().unwrap_or_else(|e| e.into_inner());
        if answered.len() >= ACCOUNT_CACHE_ENTRIES {
            answered.clear();
        }
        answered.insert((tenant, source.to_owned()), listing.clone());
        listing
    }
    /// The last answer of `account` for this account, without asking the
    /// provider: a request reads it inside its transaction after fetching the
    /// list before opening one (EX-249). Unavailable if never fetched.
    pub fn answered(&self, tenant: Uuid, source: &str) -> Listing {
        self.0
            .answered
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(tenant, source.to_owned()))
            .cloned()
            .unwrap_or(Listing {
                state: State::Unavailable,
                models: vec![],
                listed_at: None,
            })
    }
    async fn fetch(&self, tenant: Uuid, source: &str, key: &Material, force: bool) -> Listing {
        let Some(port) = self.0.sources.get(source) else {
            return Listing {
                state: State::Unavailable,
                models: vec![],
                listed_at: None,
            };
        };
        let cache = (tenant, source.to_owned());
        let held = |fresh: bool| {
            let accounts = self.0.accounts.lock().unwrap_or_else(|e| e.into_inner());
            accounts
                .get(&cache)
                .filter(|a| !fresh || a.fetched.is_some_and(|t| t.elapsed() < ACCOUNT_CACHE))
                .map(|a| (a.models.clone(), a.listed_at))
        };
        if !force {
            if let Some((models, listed_at)) = held(true) {
                return Listing {
                    state: State::Listed,
                    models,
                    listed_at: Some(listed_at),
                };
            }
        }
        match port.account_of(tenant, key).await {
            Ok(models) => {
                self.record(source, &models);
                let listed_at = time::OffsetDateTime::now_utc();
                let mut accounts = self.0.accounts.lock().unwrap_or_else(|e| e.into_inner());
                if accounts.len() >= ACCOUNT_CACHE_ENTRIES {
                    accounts.clear();
                }
                accounts.insert(
                    cache,
                    Account {
                        fetched: Some(Instant::now()),
                        listed_at,
                        models: models.clone(),
                    },
                );
                Listing {
                    state: State::Listed,
                    models,
                    listed_at: Some(listed_at),
                }
            }
            Err(Unlisted::Credentials) => Listing {
                state: State::Credentials,
                models: vec![],
                listed_at: None,
            },
            Err(Unlisted::Unavailable) => {
                if let Some(a) = self
                    .0
                    .accounts
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get_mut(&cache)
                {
                    a.fetched = None;
                }
                match held(false) {
                    Some((models, listed_at)) => Listing {
                        state: State::Stale,
                        models,
                        listed_at: Some(listed_at),
                    },
                    None => Listing {
                        state: State::Unavailable,
                        models: vec![],
                        listed_at: None,
                    },
                }
            }
        }
    }
}
/// The provider's own listed per-token price of one model shipped with the
/// release, while its list reports one. It estimates a cost for a preview or
/// a receipt and nothing else: the release ships no price, and the model runs
/// without one (ADR 0005).
#[derive(Clone)]
pub struct Quote {
    book: Book,
    listed_as: (&'static str, &'static str),
}
impl Quote {
    pub fn new(book: Book, listed_as: (&'static str, &'static str)) -> Self {
        Self { book, listed_as }
    }
    pub fn microusd_per_million_tokens(&self) -> Option<u64> {
        let (source, model) = self.listed_as;
        self.book
            .listed(source, model)
            .and_then(|l| l.price)
            .map(|p| p.input_microusd_per_million_tokens)
            .filter(|p| *p > 0)
    }
}
