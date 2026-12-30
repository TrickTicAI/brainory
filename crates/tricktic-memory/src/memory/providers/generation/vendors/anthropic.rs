//! Anthropic Messages API with an API key. Written new: Metrix Writer has no
//! Anthropic code. The answer is constrained by `output_config.format`.
use super::*;

pub(super) fn payload(c: &Call) -> Value {
    let mut output = json!({"format": {"type": "json_schema", "schema": c.schema}});
    // Thinking is adaptive and on by default; effort is its only control, and
    // `low` is the least these models accept. No sampling parameter is sent:
    // current models reject a non-default one.
    let effort = match c.reasoning {
        Reasoning::ProviderDefault => None,
        Reasoning::Off | Reasoning::Minimal | Reasoning::Low => Some("low"),
        Reasoning::Medium => Some("medium"),
        Reasoning::High => Some("high"),
    };
    if let Some(effort) = effort {
        output["effort"] = json!(effort);
    }
    // No `fallbacks`: a reply from another model is a substitution here.
    json!({
        "model": c.model, "max_tokens": c.max_output_tokens, "system": c.prompt,
        "messages": [{"role": "user", "content": c.evidence}],
        "output_config": output
    })
}
/// Anthropic reports uncached input, cache reads, cache writes and output
/// separately. Ignore extensions to the usage object that are not counters.
pub(super) fn billed_tokens(v: &Value) -> Option<adapters::BilledTokens> {
    serde::Deserialize::deserialize(v.get("usage")?).ok()
}

pub(super) fn decode(v: &Value) -> Decoded {
    let mut outcome = match v["stop_reason"].as_str() {
        Some("end_turn") => Outcome::Complete,
        Some("refusal") => Outcome::Refused,
        // EX-270: the answer so far; only completed Writer facts are kept.
        Some("max_tokens") => Outcome::Truncated,
        _ => Outcome::Unusable,
    };
    let answer = matches!(outcome, Outcome::Complete | Outcome::Truncated);
    let mut text = String::new();
    match v["content"].as_array() {
        Some(blocks) => {
            for block in blocks {
                match (block["type"].as_str(), block["text"].as_str()) {
                    (Some("thinking" | "redacted_thinking"), _) => {}
                    (Some("text"), Some(t)) => text.push_str(t),
                    _ if answer => outcome = Outcome::Unusable,
                    _ => {}
                }
            }
        }
        None if answer => outcome = Outcome::Unusable,
        None => {}
    }
    Decoded {
        model: v["model"].as_str().map(str::to_owned),
        outcome,
        text,
    }
}

/// Restore the canonical fields before the shared schema and Knowledge
/// validators run. Malformed or conflicting fields remain invalid.
pub(super) fn expand_formation(output: &mut Value) {
    let Some(facts) = output.get_mut("facts").and_then(Value::as_array_mut) else {
        return;
    };
    for fact in facts {
        let Some(knowledge) = fact.get_mut("knowledge").and_then(Value::as_object_mut) else {
            continue;
        };
        if knowledge.contains_key("category") || knowledge.contains_key("state") {
            continue;
        }
        let Some((category, state)) = knowledge
            .get("category_state")
            .and_then(Value::as_str)
            .and_then(|s| s.split_once('/'))
        else {
            continue;
        };
        let (category, state) = (json!(category), json!(state));
        knowledge.remove("category_state");
        knowledge.insert("category".into(), category);
        knowledge.insert("state".into(), state);
    }
}

const ERROR_BYTES: usize = 16 * 1024;
const ERROR_TYPES: &[&str] = &[
    "invalid_request_error",
    "authentication_error",
    "billing_error",
    "permission_error",
    "not_found_error",
    "conflict_error",
    "request_too_large",
    "rate_limit_error",
    "api_error",
    "timeout_error",
    "overloaded_error",
];

/// A slow, missing, oversized or non-JSON diagnostic must not turn a known
/// HTTP rejection into an uncertain transport error.
pub(super) async fn error_labels(mut response: reqwest::Response) -> (&'static str, &'static str) {
    let read = async {
        if response
            .content_length()
            .is_some_and(|n| n > ERROR_BYTES as u64)
        {
            return None;
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if body.len() + chunk.len() > ERROR_BYTES {
                return None;
            }
            body.extend_from_slice(&chunk);
        }
        let value: Value = serde_json::from_slice(&body).ok()?;
        let error = value.get("error")?;
        let kind = ERROR_TYPES
            .iter()
            .copied()
            .find(|s| error["type"].as_str() == Some(*s))
            .unwrap_or("other");
        let message = error["message"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase();
        Some((kind, reason(kind, &message)))
    };
    tokio::time::timeout(Duration::from_secs(1), read)
        .await
        .ok()
        .flatten()
        .unwrap_or(("other", "other"))
}

fn reason(kind: &str, message: &str) -> &'static str {
    let mentions = |words: &[&str]| words.iter().any(|w| message.contains(w));
    if kind == "billing_error"
        || mentions(&[
            "credit balance",
            "insufficient credit",
            "out of credits",
            "billing",
            "spend limit",
            "spending limit",
        ])
    {
        "credits"
    } else if matches!(kind, "permission_error" | "authentication_error")
        || mentions(&[
            "permission",
            "organization",
            "organisation",
            "access denied",
            "not have access",
        ])
    {
        "access"
    } else if mentions(&["effort", "thinking"]) {
        // output_config.effort is a parameter error, not a format error.
        "parameter"
    } else if mentions(&["schema", "output_config"]) {
        "schema"
    } else if message.contains("model")
        && (kind == "not_found_error"
            || mentions(&[
                "unknown",
                "not found",
                "not_found",
                "does not exist",
                "unavailable",
                "not available",
                "not supported",
            ]))
    {
        "model"
    } else {
        "other"
    }
}
