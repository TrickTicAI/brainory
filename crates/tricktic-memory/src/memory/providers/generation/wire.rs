use super::*;
pub(super) fn payload(c: &Contract, m: &Model, input: &Value) -> Result<Value> {
    let r = request(input)?;
    if !c.modes.contains(&r.mode) {
        return Err(Error::Unavailable);
    }
    let max = m
        .parameters
        .get("max_tokens")
        .map_or(Some(c.max_output_tokens.into()), Value::as_u64)
        .ok_or(Error::Invalid)?;
    if !(256..=u64::from(c.max_output_tokens)).contains(&max) {
        return Err(Error::Invalid);
    }
    let max = if r.mode.recall_time() {
        max.min(1024)
    } else {
        max
    };
    let temp = m
        .parameters
        .get("temperature")
        .map_or(Some(0.), Value::as_f64)
        .ok_or(Error::Invalid)?;
    if !temp.is_finite() || !(0.0..=1.0).contains(&temp) {
        return Err(Error::Invalid);
    }
    let mut provider =
        json!({"only":[c.provider],"allow_fallbacks":false,"require_parameters":true});
    match c.retention {
        Retention::ProviderPolicyUnknown => {}
        Retention::CollectionDenied => provider["data_collection"] = json!("deny"),
        Retention::ZeroRetentionRoutingRequired => {
            provider["data_collection"] = json!("deny");
            provider["zdr"] = json!(true);
        }
    }
    let payload = json!({"model":m.model,"stream":false,"temperature":temp,"max_tokens":max,"provider":provider,
        "messages":[{"role":"system","content":prompts::prompt(r.mode)},{"role":"user","content":serde_json::to_string(&r.evidence)?}],
        "response_format":{"type":"json_schema","json_schema":{"name":r.mode.schema_revision().replace('.',"_"),"strict":true,"schema":schemas::schema(r.mode)}}});
    if serde_json::to_vec(&payload)?.len() > request_payload_limit(&r) {
        return Err(Error::Invalid);
    }
    Ok(payload)
}
pub(super) fn decode(m: &Model, input: &Value, body: &[u8]) -> Result<adapters::Reply> {
    request(input)?;
    if body.len() > MAX_OUTPUT_BYTES {
        return Err(Error::Response);
    }
    let value: Value = serde_json::from_slice(body)?;
    // Preserve available billing even when envelope fields are malformed.
    // An absent model or choice remains invalid in the registry validator.
    let model = value["model"].as_str().unwrap_or("");
    let absent = Value::Null;
    let choice = value["choices"]
        .as_array()
        .filter(|choices| choices.len() == 1)
        .and_then(|choices| choices.first())
        .unwrap_or(&absent);
    let refused =
        choice["finish_reason"] == "content_filter" || !choice["message"]["refusal"].is_null();
    let mut output = Value::Null;
    if choice["finish_reason"] == "stop"
        && !refused
        && (choice["message"]["tool_calls"].is_null()
            || choice["message"]["tool_calls"]
                .as_array()
                .is_some_and(|a| a.is_empty()))
    {
        if let Some(text) = choice["message"]["content"].as_str() {
            // Historical fence tolerance is bounded to a complete outer fence.
            let text = text.trim();
            let text = if let Some(t) = text
                .strip_prefix("```json\n")
                .or_else(|| text.strip_prefix("```\n"))
            {
                t.strip_suffix("```").map(str::trim).unwrap_or("")
            } else {
                text
            };
            output = serde_json::from_str(text).unwrap_or(Value::Null);
        }
    }
    let cost = value["usage"]["cost"]
        .as_f64()
        .filter(|v| v.is_finite() && *v >= 0. && *v <= (i64::MAX as f64) / 1_000_000.)
        .map_or(Cost::Unknown, |v| Cost::Observed {
            microusd: (v * 1_000_000.).ceil() as u64,
        });
    Ok(adapters::Reply {
        value: if refused {
            json!({"output":null,"disposition":"refused"})
        } else {
            json!({"output":output})
        },
        observed_model: model.into(),
        // OpenRouter does not attest weights. This is the reviewed assignment
        // receipt, not a fabricated upstream immutable model-version receipt.
        billed_tokens: None,
        observed_revision: m.model_revision.clone(),
        cost,
    })
}
