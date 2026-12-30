use super::*;
use memory_protocol::memory::providers::embeddings::Usage;
use serde::Deserialize;
pub(super) fn tokens_upper(r: &Request) -> u64 {
    // UTF-8 bytes + framing is a conservative token bound; billable Voyage input
    // repeats the query for each document. Never use a chars/4 cost guess.
    r.documents
        .iter()
        .map(|d| (r.query.len() + d.text.len() + 128) as u64)
        .sum()
}
/// The name the pinned route answers with, for each model it is asked for.
fn upstream_alias(m: &Model) -> Option<&'static str> {
    match (m.model.as_str(), m.model_revision.as_str()) {
        (OPENROUTER_MODEL, OPENROUTER_REVISION) => Some("rerank-3"),
        (OPENROUTER_LITE_MODEL, OPENROUTER_LITE_REVISION) => Some("rerank-3-lite"),
        _ => None,
    }
}
pub(super) fn payload(m: &Model, input: &Value) -> Result<Value> {
    let r = request(input)?;
    let texts = r.documents.into_iter().map(|d| d.text).collect::<Vec<_>>();
    match m.provider.as_str() {
        OPENROUTER_PROVIDER if upstream_alias(m).is_some() => Ok(
            json!({"model":m.model,"query":r.query,"top_n":texts.len(),"documents":texts,
                "provider":{"only":["voyageai"],"allow_fallbacks":false,"require_parameters":true}}),
        ),
        "voyage-rerank" if m.model == VOYAGE_MODEL && m.model_revision == VOYAGE_REVISION => Ok(
            json!({"model":m.model,"query":r.query,"documents":texts,"return_documents":false,"truncation":false}),
        ),
        "tei-rerank" => {
            Ok(json!({"query":r.query,"texts":texts,"raw_scores":false,"truncate":false}))
        }
        _ => Err(Error::Invalid),
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TeiScore {
    index: usize,
    #[serde(alias = "relevance_score")]
    score: f64,
}
#[derive(Deserialize)]
struct VoyageScore {
    index: usize,
    relevance_score: f64,
}
#[derive(Deserialize)]
struct Voyage {
    model: String,
    data: Vec<VoyageScore>,
    usage: Option<Tokens>,
}
#[derive(Deserialize)]
struct OpenRouter {
    model: String,
    results: Vec<VoyageScore>,
    usage: Option<Billed>,
}
/// OpenRouter reports what the request cost, in US dollars, with its usage.
#[derive(Deserialize)]
struct Billed {
    total_tokens: u64,
    cost: Option<f64>,
}
#[derive(Deserialize)]
struct Tokens {
    total_tokens: u64,
}
pub(super) fn decode(
    m: &Model,
    input: &Value,
    body: &[u8],
    rate: Option<&RateCard>,
) -> Result<adapters::Reply> {
    let r = request(input)?;
    let mut reported = None;
    let (indexed, usage) = match m.provider.as_str() {
        OPENROUTER_PROVIDER => {
            let v: OpenRouter = serde_json::from_slice(body).map_err(|_| Error::Response)?;
            // Exact upstream alias observed through the pinned OpenRouter route.
            // One model's name is never accepted for the other.
            if v.model != m.model && upstream_alias(m) != Some(v.model.as_str()) {
                return Err(Error::Response);
            }
            if let Some(cost) = v.usage.as_ref().and_then(|u| u.cost) {
                if !cost.is_finite() || cost < 0.0 || cost * 1e6 > i64::MAX as f64 {
                    return Err(Error::Response);
                }
                reported = Some((cost * 1e6).ceil() as u64);
            }
            (
                v.results
                    .into_iter()
                    .map(|d| (d.index, d.relevance_score))
                    .collect::<Vec<_>>(),
                v.usage.map(|v| Usage::Reported {
                    input_tokens: v.total_tokens,
                    total_tokens: v.total_tokens,
                }),
            )
        }
        "voyage-rerank" => {
            let v: Voyage = serde_json::from_slice(body).map_err(|_| Error::Response)?;
            if v.model != m.model {
                return Err(Error::Response);
            }
            let usage = v.usage.map(|v| Usage::Reported {
                input_tokens: v.total_tokens,
                total_tokens: v.total_tokens,
            });
            (
                v.data
                    .into_iter()
                    .map(|d| (d.index, d.relevance_score))
                    .collect::<Vec<_>>(),
                usage,
            )
        }
        "tei-rerank" => {
            // Preserve TEI array and the historical results-envelope compatibility.
            let v: Value = serde_json::from_slice(body).map_err(|_| Error::Response)?;
            let scores: Vec<TeiScore> = serde_json::from_value(if v.is_array() {
                v
            } else {
                v.get("results").cloned().ok_or(Error::Response)?
            })
            .map_err(|_| Error::Response)?;
            (
                scores.into_iter().map(|d| (d.index, d.score)).collect(),
                Some(Usage::Unknown),
            )
        }
        _ => return Err(Error::Invalid),
    };
    let mut scores = Vec::new();
    for (index, score) in indexed {
        let d = r.documents.get(index).ok_or(Error::Response)?;
        scores.push(Score {
            id: d.id.clone(),
            score,
        });
    }
    let value = serde_json::to_value(Response {
        scores,
        usage: usage.clone(),
    })?;
    response(input, &value)?;
    // The provider's own figure comes first; an installed card only
    // estimates where the provider reports none.
    let cost = match (reported, usage, rate) {
        (Some(microusd), ..) => Cost::Observed { microusd },
        (None, Some(Usage::Reported { total_tokens, .. }), Some(r)) => Cost::Estimated {
            microusd: r.cost(total_tokens).ok_or(Error::Response)?,
        },
        _ if m.placement != Placement::Cloud => Cost::Observed { microusd: 0 },
        _ => Cost::Unknown,
    };
    Ok(adapters::Reply {
        value,
        observed_model: m.model.clone(),
        billed_tokens: None,
        observed_revision: m.model_revision.clone(),
        cost,
    })
}
