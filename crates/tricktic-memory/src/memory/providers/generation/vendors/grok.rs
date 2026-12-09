//! xAI serves an OpenAI-shaped chat-completions API, not the Responses API.
//! Ported from Metrix Writer; its JSON mode is replaced by a strict
//! `json_schema` response format.
use super::*;

pub(super) fn payload(c: &Call) -> Value {
    let mut body = json!({
        "model": c.model,
        "messages": [{"role": "system", "content": c.prompt}, {"role": "user", "content": c.evidence}],
        "response_format": {"type": "json_schema", "json_schema": {"name": c.name, "strict": true, "schema": c.schema}},
        "temperature": 0, "max_tokens": c.max_output_tokens
    });
    if let Some(effort) = c.reasoning.effort() {
        body["reasoning_effort"] = json!(effort);
    }
    body
}
pub(super) fn decode(v: &Value) -> Decoded {
    let absent = Value::Null;
    let choice = v["choices"]
        .as_array()
        .filter(|choices| choices.len() == 1)
        .and_then(|choices| choices.first())
        .unwrap_or(&absent);
    let message = &choice["message"];
    let outcome = if choice["finish_reason"] == "content_filter" || !message["refusal"].is_null() {
        Outcome::Refused
    } else if choice["finish_reason"] == "stop"
        && message["content"].is_string()
        && message["tool_calls"]
            .as_array()
            .is_none_or(|a| a.is_empty())
    {
        Outcome::Complete
    } else {
        Outcome::Unusable
    };
    Decoded {
        model: v["model"].as_str().map(str::to_owned),
        outcome,
        text: message["content"].as_str().unwrap_or_default().to_owned(),
    }
}
