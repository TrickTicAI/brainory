//! EX-67: read-only insight over records the service already keeps. The
//! delivery ledger reads recall receipts, the write ledger reads consolidation
//! decisions and the scoreboard aggregates both with the eligible feedback
//! view. Nothing here stores memory content; rows carry IDs, revisions, ranks,
//! times, purposes and reason codes only.
use crate::memory::store::items::{formatted, Error, ItemStore, Result};
use memory_protocol::{
    memory::{Fence, Scope},
    Uuid,
};
use serde_json::{json, Value};
use sqlx::Row;
use std::collections::BTreeMap;
use time::OffsetDateTime;

mod ledger;
mod scoreboard;
#[cfg(test)]
mod tests;

/// The largest page either ledger returns; the screens ask for 50.
pub const PAGE_LIMIT: i64 = 50;
/// Purposes a receipt or decision can carry. Only `user` is user traffic.
pub const PURPOSES: &[&str] = &["user", "probe", "internal", "setup", "replay"];
/// What a user-quality figure leaves out, as the scoreboard attests it.
pub const EXCLUDED: &[&str] = &["probe", "internal", "setup", "replay"];

/// A receipt's purpose. `$2` is the binding's account. A receipt's own
/// synthetic marker wins; otherwise its recorded purpose; an ordinary recall
/// in a session an internal capture source recorded is internal too.
pub(crate) const RECEIPT_PURPOSE: &str = "CASE WHEN r.traffic IS NOT NULL THEN r.traffic WHEN r.purpose='recall_test' THEN 'replay' WHEN r.purpose IN ('setup','internal') THEN r.purpose WHEN r.session_id IS NOT NULL AND EXISTS(SELECT 1 FROM memory_capture_sources s JOIN memory_facade_bindings sb ON sb.id=s.binding_id WHERE sb.account_id=$2 AND s.actor_id=r.actor_id AND s.session_id=r.session_id AND s.internal) THEN 'internal' ELSE 'user' END";

pub struct Insight {
    store: ItemStore,
}
impl Insight {
    pub fn new(store: ItemStore) -> Self {
        Self { store }
    }
}

/// Query parameters, each named at most once and only from `allowed`.
pub(crate) fn params(query: Option<&str>, allowed: &[&str]) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    let Some(query) = query.filter(|q| !q.is_empty()) else {
        return Ok(out);
    };
    if query.len() > 2048 {
        return Err(Error::Invalid);
    }
    let url = reqwest::Url::parse(&format!("http://fixture.invalid/?{query}"))
        .map_err(|_| Error::Invalid)?;
    for (key, value) in url.query_pairs() {
        if !allowed.contains(&key.as_ref())
            || out.insert(key.into_owned(), value.into_owned()).is_some()
        {
            return Err(Error::Invalid);
        }
    }
    Ok(out)
}

fn micros(t: OffsetDateTime) -> i64 {
    (t.unix_timestamp_nanos() / 1000) as i64
}
fn from_micros(us: i64) -> Result<OffsetDateTime> {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(us) * 1000).map_err(|_| Error::Invalid)
}
fn timestamp(v: &str) -> Result<OffsetDateTime> {
    OffsetDateTime::parse(v, &time::format_description::well_known::Rfc3339)
        .map_err(|_| Error::Invalid)
}

/// Where a ledger page continues: the snapshot high-water mark every page of
/// one listing shares, and the last row returned. Opaque to clients.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cursor {
    pub snapshot: OffsetDateTime,
    pub at: OffsetDateTime,
    pub id: Uuid,
    pub ordinal: i64,
}
impl Cursor {
    pub fn encode(&self) -> String {
        format!(
            "v1.{}.{}.{}.{}",
            micros(self.snapshot),
            micros(self.at),
            self.id.simple(),
            self.ordinal
        )
    }
    pub fn decode(v: &str) -> Result<Self> {
        let parts: Vec<_> = v.split('.').collect();
        let [version, snapshot, at, id, ordinal] = parts.as_slice() else {
            return Err(Error::Invalid);
        };
        if *version != "v1" || id.len() != 32 {
            return Err(Error::Invalid);
        }
        let number = |v: &str| v.parse::<i64>().map_err(|_| Error::Invalid);
        let cursor = Self {
            snapshot: from_micros(number(snapshot)?)?,
            at: from_micros(number(at)?)?,
            id: id.parse().map_err(|_| Error::Invalid)?,
            ordinal: number(ordinal)?,
        };
        if cursor.at > cursor.snapshot || cursor.ordinal < 0 {
            return Err(Error::Invalid);
        }
        Ok(cursor)
    }
}

/// The filters both ledgers share, parsed and checked.
pub(crate) struct Filters {
    pub limit: i64,
    pub cursor: Option<Cursor>,
    pub snapshot: Option<OffsetDateTime>,
    pub purpose: Option<String>,
    pub session: Option<Uuid>,
    pub run: Option<Uuid>,
    pub since: Option<OffsetDateTime>,
    pub until: Option<OffsetDateTime>,
    /// A run or session filter that names no possible ID matches nothing.
    pub matches_nothing: bool,
}
impl Filters {
    pub fn parse(p: &BTreeMap<String, String>) -> Result<Self> {
        let limit = match p.get("limit") {
            Some(v) => v.parse::<i64>().map_err(|_| Error::Invalid)?,
            None => PAGE_LIMIT,
        };
        if !(1..=PAGE_LIMIT).contains(&limit) {
            return Err(Error::Invalid);
        }
        let purpose = p.get("purpose").filter(|v| !v.is_empty()).cloned();
        if purpose.as_deref().is_some_and(|v| !PURPOSES.contains(&v)) {
            return Err(Error::Invalid);
        }
        let mut matches_nothing = false;
        // Run and session IDs are UUIDs here; anything else names no record.
        let mut id = |key: &str| -> Result<Option<Uuid>> {
            match p.get(key).filter(|v| !v.is_empty()) {
                None => Ok(None),
                Some(v) if v.len() > 128 => Err(Error::Invalid),
                Some(v) => Ok(v.parse().ok().or_else(|| {
                    matches_nothing = true;
                    None
                })),
            }
        };
        let session = id("session_id")?;
        let run = id("run_id")?;
        let time = |key: &str| p.get(key).map(|v| timestamp(v)).transpose();
        let (since, until) = (time("since")?, time("until")?);
        if since.zip(until).is_some_and(|(a, b)| a >= b) {
            return Err(Error::Invalid);
        }
        let cursor = p
            .get("cursor")
            .filter(|v| !v.is_empty())
            .map(|v| Cursor::decode(v))
            .transpose()?;
        let snapshot = p
            .get("snapshot_revision")
            .filter(|v| !v.is_empty())
            .map(|v| {
                v.parse::<i64>()
                    .map_err(|_| Error::Invalid)
                    .and_then(from_micros)
            })
            .transpose()?;
        if let (Some(c), Some(s)) = (cursor, snapshot) {
            if c.snapshot != s {
                return Err(Error::Expired);
            }
        }
        Ok(Self {
            limit,
            cursor,
            snapshot: cursor.map(|c| c.snapshot).or(snapshot),
            purpose,
            session,
            run,
            since,
            until,
            matches_nothing,
        })
    }
    /// The high-water mark for this listing: the one the cursor or caller
    /// carries, else now. A mark in the future is refused.
    pub fn high_water(&self, now: OffsetDateTime) -> Result<OffsetDateTime> {
        match self.snapshot {
            Some(s) if s > now => Err(Error::Invalid),
            Some(s) => Ok(s),
            None => Ok(now),
        }
    }
    pub fn echo(&self) -> Value {
        json!({
            "purpose": self.purpose,
            "session_id": self.session,
            "run_id": self.run,
            "since": self.since.map(formatted),
            "until": self.until.map(formatted),
        })
    }
}

/// A reason code is shown; free text from a model never is.
pub(crate) fn reason_code(reason: &str) -> Option<&str> {
    (!reason.is_empty()
        && reason.len() <= 80
        && reason
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'))
    .then_some(reason)
}
