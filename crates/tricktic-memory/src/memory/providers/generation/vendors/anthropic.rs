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
pub(super) fn decode(v: &Value) -> Decoded {
    let mut outcome = match v["stop_reason"].as_str() {
        Some("end_turn") => Outcome::Complete,
        Some("refusal") => Outcome::Refused,
        _ => Outcome::Unusable,
    };
    let mut text = String::new();
    match v["content"].as_array() {
        Some(blocks) => {
            for block in blocks {
                match (block["type"].as_str(), block["text"].as_str()) {
                    (Some("thinking" | "redacted_thinking"), _) => {}
                    (Some("text"), Some(t)) => text.push_str(t),
                    _ if outcome == Outcome::Complete => outcome = Outcome::Unusable,
                    _ => {}
                }
            }
        }
        None if outcome == Outcome::Complete => outcome = Outcome::Unusable,
        None => {}
    }
    Decoded {
        model: v["model"].as_str().map(str::to_owned),
        outcome,
        text,
    }
}
