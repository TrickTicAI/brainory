//! OpenAI-compatible response ordering is validated, never guessed.
use super::*;
use serde::Deserialize;

pub(super) fn payload(model: &Model, input: &Value) -> Result<Value> {
    let r = request(input)?;
    let space = space::validate(model, 1)?;
    if r.dimensions != space.dimensions {
        return Err(Error::Invalid);
    }
    Ok(match model.provider.as_str() {
        OPENROUTER => json!({"model":model.model,"input":r.texts,"dimensions":r.dimensions,
            "encoding_format":"float","provider":{"allow_fallbacks":false,"require_parameters":true}}),
        OPENROUTER_VOYAGE => json!({"model":model.model,"input":r.texts,"dimensions":r.dimensions,
            "input_type":r.purpose,"encoding_format":"float",
            "provider":{"only":["voyageai"],"allow_fallbacks":false,"require_parameters":true}}),
        VOYAGE => json!({"model":model.model,"input":r.texts,"input_type":r.purpose,
            "output_dimension":r.dimensions,"output_dtype":"float","truncation":false}),
        _ => return Err(Error::Unavailable),
    })
}
#[derive(Deserialize)]
struct Response {
    object: String,
    model: String,
    data: Vec<Datum>,
    usage: Option<TokenUsage>,
}
#[derive(Deserialize)]
struct Datum {
    object: String,
    index: usize,
    embedding: Vec<f64>,
}
#[derive(Deserialize)]
struct TokenUsage {
    prompt_tokens: Option<u64>,
    total_tokens: u64,
    cost: Option<f64>,
}
pub(super) fn tokens_upper(r: &Encode) -> u64 {
    r.texts.iter().map(|t| t.len() as u64 + 128).sum()
}
fn usage_violation(r: &Encode, usage: &TokenUsage) -> Option<&'static str> {
    let input = usage.prompt_tokens.unwrap_or(usage.total_tokens);
    if input == 0 {
        Some("zero_input_tokens")
    } else if usage.total_tokens < input {
        Some("total_below_input_tokens")
    } else if usage.total_tokens > tokens_upper(r) {
        Some("total_above_input_bound")
    } else {
        None
    }
}
/// Inspect only a rejected, bounded response. Persist a fixed category, never
/// provider text, query text, raw accounting values or the response body.
pub(super) fn failure(input: &Value, body: &[u8], subtype: &'static str) -> adapters::Failure {
    let mut failure = adapters::reported(adapters::Class::InvalidOutput, subtype);
    if subtype == "token_usage" {
        if let (Ok(r), Ok(response), adapters::Failure::Reported(report)) = (
            request(input),
            serde_json::from_slice::<Response>(body),
            &mut failure,
        ) {
            report.check = response.usage.as_ref().and_then(|u| usage_violation(&r, u));
        }
    }
    failure
}
pub(super) fn decode_checked(
    model: &Model,
    input: &Value,
    body: &[u8],
    rate: Option<&RateCard>,
) -> std::result::Result<adapters::Reply, &'static str> {
    let r = request(input).map_err(|_| "invalid_request")?;
    let mut response: Response = serde_json::from_slice(body).map_err(|e| {
        if e.is_syntax() {
            "response_json"
        } else {
            "response_shape"
        }
    })?;
    // OpenRouter's Voyage response uses the upstream ID (synthetic route proof,
    // 2026-10-05). Only this exact alias belongs to the pinned route; never strip
    // arbitrary prefixes or accept another Voyage model into this vector space.
    let model_matches = response.model == model.model
        || (model.provider == OPENROUTER_VOYAGE
            && model.model == OPENROUTER_VOYAGE_MODEL
            && response.model == "voyage-4-large");
    if response.object != "list" {
        return Err("response_shape");
    }
    if !model_matches {
        return Err("model_identity");
    }
    if response.data.len() != r.texts.len() {
        return Err("vector_count");
    }
    response.data.sort_by_key(|d| d.index);
    for (index, data) in response.data.iter_mut().enumerate() {
        if data.index != index || data.object != "embedding" {
            return Err("vector_index");
        }
        if data.embedding.len() != r.dimensions {
            return Err("vector_dimensions");
        }
        space::vector(&mut data.embedding, r.dimensions).map_err(|_| "vector_values")?;
    }
    let (usage, cost) = if let Some(usage) = response.usage {
        let input_tokens = usage.prompt_tokens.unwrap_or(usage.total_tokens);
        if usage_violation(&r, &usage).is_some() {
            return Err("token_usage");
        }
        let cost = if let Some(cost) = usage.cost {
            if !matches!(model.provider.as_str(), OPENROUTER | OPENROUTER_VOYAGE)
                || !cost.is_finite()
                || cost < 0.0
                || cost * 1e6 > i64::MAX as f64
            {
                return Err("reported_cost");
            }
            Cost::Observed {
                microusd: (cost * 1e6).ceil() as u64,
            }
        } else if let Some(rate) = rate {
            Cost::Estimated {
                microusd: rate.cost(input_tokens).ok_or("estimated_cost")?,
            }
        } else {
            Cost::Unknown
        };
        (
            Usage::Reported {
                input_tokens,
                total_tokens: usage.total_tokens,
            },
            cost,
        )
    } else {
        (Usage::Unknown, Cost::Unknown)
    };
    Ok(adapters::Reply {
        observed_model: model.model.clone(),
        // The pin identifies this adapter contract, not a provider weight hash.
        billed_tokens: None,
        observed_revision: revision(&model.provider)
            .map_err(|_| "model_identity")?
            .into(),
        value: serde_json::to_value(Encoded {
            space: model.space.clone().ok_or("space_identity")?,
            vectors: response.data.into_iter().map(|d| d.embedding).collect(),
            usage: Some(usage),
        })
        .map_err(|_| "response_encoding")?,
        cost,
    })
}

#[cfg(test)]
pub(super) fn decode(
    model: &Model,
    input: &Value,
    body: &[u8],
    rate: Option<&RateCard>,
) -> Result<adapters::Reply> {
    decode_checked(model, input, body, rate).map_err(|_| Error::Response)
}
