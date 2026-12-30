//! EX-309: the paid search providers that refuse every call of an account.
//! Without them a lookup falls back to matching words and still looks healthy.
use super::*;
use sqlx::{Postgres, Transaction};
use std::collections::BTreeMap;

/// One provider's refusals for one cause, from its own answers on record.
pub(super) struct Refusal {
    provider: String,
    /// "embedding" finds memories by meaning, "rerank" puts them in order.
    steps: Vec<&'static str>,
    pub(super) since: OffsetDateTime,
    cause: &'static str,
    api_status: i32,
}

/// Search step, provider, start, and the status of the last refusal.
pub(super) type Row = (String, String, OffsetDateTime, i32);

/// Read when health is asked for, so an incident is over with the next
/// successful call. The binding's whole account shares the provider.
pub(super) async fn current(
    tx: &mut Transaction<'static, Postgres>,
    account: memory_protocol::Uuid,
) -> Result<Vec<Refusal>> {
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT surface,provider,since,api_status FROM memory_provider_refusals($1) ORDER BY since,surface",
    )
    .bind(account)
    .fetch_all(&mut **tx)
    .await?;
    Ok(incidents(rows))
}

/// Two steps that a provider began to refuse this close together are one incident.
const TOGETHER: time::Duration = time::Duration::minutes(10);

/// One account pays for both steps at a provider. Refused for the same cause
/// from about the same time, that is one incident with one remedy. Each entry
/// begins when all the calls it names were refused, so with the latest start.
pub(super) fn incidents(rows: Vec<Row>) -> Vec<Refusal> {
    // First each step by itself: a provider can be in use under two names.
    let mut latest = BTreeMap::new();
    for (surface, provider, since, api_status) in rows {
        let provider = match provider.split('-').next() {
            Some("openrouter") => "OpenRouter".into(),
            Some("voyage") => "Voyage".into(),
            _ => provider,
        };
        let step = if surface == "memory.rerank" {
            "rerank"
        } else {
            "embedding"
        };
        let cause = match api_status {
            402 => "credit",
            429 => "limit",
            _ => "key",
        };
        let start = latest
            .entry((provider, cause, step))
            .or_insert((since, api_status));
        *start = (*start).max((since, api_status));
    }
    // Then the two steps of one provider and cause, which are neighbours here.
    let mut refusals: Vec<Refusal> = Vec::new();
    for ((provider, cause, step), (since, api_status)) in latest {
        match refusals.last_mut() {
            Some(r)
                if r.provider == provider
                    && r.cause == cause
                    && (r.since - since).abs() <= TOGETHER =>
            {
                r.steps.push(step);
                (r.since, r.api_status) = (r.since, r.api_status).max((since, api_status));
            }
            _ => refusals.push(Refusal {
                provider,
                steps: vec![step],
                since,
                cause,
                api_status,
            }),
        }
    }
    // Stable, so entries of the same time stay in the order of the map.
    refusals.sort_by_key(|r| r.since);
    refusals
}

/// What the owner reads about one incident, around the time it began.
struct Words {
    what: String,
    why: &'static str,
    /// What it means for lookups, and what the owner does.
    then: String,
}
impl Refusal {
    fn words(&self) -> Words {
        let (step, effect) = match self.steps[..] {
            ["embedding"] => (
                "find memories by meaning",
                "Lookups only match words, so they miss some memories.",
            ),
            ["rerank"] => (
                "put the best match first",
                "The best match is not always first.",
            ),
            ["embedding", "rerank"] => (
                "find memories by meaning and to put the best match first",
                "Lookups only match words, so they miss some memories, and the best match is not always first.",
            ),
            // Not built by incidents(). It must not claim a step that still works.
            _ => ("help with lookups", "Lookups may miss some memories."),
        };
        let p = &self.provider;
        let (why, remedy) = match self.cause {
            "credit" => (
                "your credit there is used up",
                format!("Add credit at {p}."),
            ),
            "limit" => (
                "your usage or rate limit there is reached",
                format!("Raise the limit at {p}, or wait until it resets."),
            ),
            _ => (
                "it does not accept your key",
                format!("Connect a working {p} key under Models."),
            ),
        };
        Words {
            what: format!("{p} refuses every call to {step}"),
            why,
            then: format!("{effect} {remedy}"),
        }
    }
}
const NOTE: &str = "Saving still works. This notice ends by itself once the calls succeed again.";

/// The settings app shows these words with the time as the owner's clock has it.
pub(super) fn component(refusals: &[Refusal]) -> Value {
    let refusing = refusals.iter().map(|r| {
        let w = r.words();
        json!({"provider":r.provider,"steps":r.steps,"since":formatted(r.since),"cause":r.cause,
            "api_status":r.api_status,"what":w.what,"why":w.why,"then":w.then})
    });
    json!({"status": if refusals.is_empty() {"healthy"} else {"degraded"},
        "refusing": refusing.collect::<Vec<_>>(),"note":NOTE})
}

/// The same words for clients that show a reason as text.
pub(super) fn message(refusals: &[Refusal]) -> String {
    let mut text = String::new();
    for r in refusals {
        let (w, since) = (r.words(), formatted(r.since));
        text += &format!("{}. This began {since}: {}. {} ", w.what, w.why, w.then);
    }
    text + NOTE
}
