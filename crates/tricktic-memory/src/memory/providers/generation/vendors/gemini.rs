//! Gemini `generateContent`. Ported from Metrix Writer; its JSON mode gains
//! the response JSON schema.
use super::*;

pub(super) fn payload(c: &Call) -> Value {
    let mut config = json!({
        "candidateCount": 1, "responseMimeType": "application/json",
        "responseJsonSchema": c.schema, "maxOutputTokens": c.max_output_tokens
    });
    // Gemini has no "none" effort: a zero thinking budget is how a model that
    // allows it stops thinking.
    match c.reasoning {
        Reasoning::ProviderDefault => {}
        Reasoning::Off => config["thinkingConfig"] = json!({"thinkingBudget": 0}),
        level => {
            config["thinkingConfig"] =
                json!({"thinkingLevel": level.effort().map(str::to_uppercase)})
        }
    }
    json!({
        "systemInstruction": {"parts": [{"text": c.prompt}]},
        "contents": [{"role": "user", "parts": [{"text": c.evidence}]}],
        "generationConfig": config
    })
}
pub(super) fn decode(v: &Value) -> Decoded {
    let absent = Value::Null;
    let candidate = v["candidates"]
        .as_array()
        .filter(|candidates| candidates.len() == 1)
        .and_then(|candidates| candidates.first())
        .unwrap_or(&absent);
    let mut text = String::new();
    let mut outcome = if !v["promptFeedback"]["blockReason"].is_null() {
        Outcome::Refused
    } else {
        match candidate["finishReason"].as_str() {
            Some("STOP") => Outcome::Complete,
            Some(
                "SAFETY" | "RECITATION" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII" | "LANGUAGE",
            ) => Outcome::Refused,
            _ => Outcome::Unusable,
        }
    };
    if outcome == Outcome::Complete {
        match candidate["content"]["parts"].as_array() {
            Some(parts) => {
                for part in parts {
                    if part["thought"] == true {
                        continue;
                    }
                    match part["text"].as_str() {
                        Some(t) => text.push_str(t),
                        None => outcome = Outcome::Unusable,
                    }
                }
            }
            None => outcome = Outcome::Unusable,
        }
    }
    Decoded {
        model: v["modelVersion"].as_str().map(str::to_owned),
        outcome,
        text,
    }
}
