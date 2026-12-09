//! OpenAI Responses API. Ported from Metrix Writer; its JSON mode is replaced
//! by a strict `json_schema` text format.
use super::*;

pub(super) fn payload(c: &Call) -> Value {
    let mut body = json!({
        "model": c.model, "instructions": c.prompt, "store": false,
        "input": [{"role": "user", "content": c.evidence}],
        "text": {"format": {"type": "json_schema", "name": c.name, "strict": true, "schema": c.schema}},
        "max_output_tokens": c.max_output_tokens
    });
    if let Some(effort) = c.reasoning.effort() {
        body["reasoning"] = json!({"effort": effort});
    }
    body
}
pub(super) fn decode(v: &Value) -> Decoded {
    let mut outcome = if v["status"] == "completed" {
        Outcome::Complete
    } else {
        Outcome::Unusable
    };
    let mut text = String::new();
    let absent = Vec::new();
    for output in v["output"].as_array().unwrap_or(&absent) {
        // Reasoning is a separate Responses item, never the answer.
        if output["type"] == "reasoning" {
            continue;
        }
        if output["type"] != "message" {
            outcome = Outcome::Unusable;
            break;
        }
        for part in output["content"].as_array().unwrap_or(&absent) {
            match (part["type"].as_str(), part["text"].as_str()) {
                (Some("refusal"), _) => outcome = Outcome::Refused,
                (Some("output_text"), Some(t)) => text.push_str(t),
                _ if outcome == Outcome::Complete => outcome = Outcome::Unusable,
                _ => {}
            }
        }
    }
    if v["incomplete_details"]["reason"] == "content_filter" {
        outcome = Outcome::Refused;
    }
    Decoded {
        model: v["model"].as_str().map(str::to_owned),
        outcome,
        text,
    }
}
