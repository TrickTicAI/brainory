//! Independent local validation; remote strict-schema support is not authority.
use super::*;
pub(super) fn check(schema: &Value, value: &Value) -> Result<()> {
    if let Some(variants) = schema.get("anyOf").and_then(Value::as_array) {
        return if variants.iter().any(|s| check(s, value).is_ok()) {
            Ok(())
        } else {
            Err(Error::Response)
        };
    }
    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        if !values.contains(value) {
            return Err(Error::Response);
        }
    }
    let kind = schema["type"].as_str();
    match kind {
        Some("object") => {
            let obj = value.as_object().ok_or(Error::Response)?;
            let properties = schema["properties"].as_object().ok_or(Error::Response)?;
            let required = schema["required"].as_array().ok_or(Error::Response)?;
            // Every required key, and no key the schema does not name.
            if required
                .iter()
                .any(|key| key.as_str().is_none_or(|key| !obj.contains_key(key)))
                || obj.keys().any(|key| !properties.contains_key(key))
            {
                return Err(Error::Response);
            }
            for (key, v) in obj {
                check(&properties[key], v)?;
            }
        }
        Some("array") => {
            let a = value.as_array().ok_or(Error::Response)?;
            if a.len() > schema["maxItems"].as_u64().ok_or(Error::Response)? as usize {
                return Err(Error::Response);
            }
            for v in a {
                check(&schema["items"], v)?;
            }
        }
        Some("string") => {
            let s = value.as_str().ok_or(Error::Response)?;
            if let Some(max) = schema.get("maxLength") {
                if s.chars().count() > max.as_u64().ok_or(Error::Response)? as usize {
                    return Err(Error::Response);
                }
            }
        }
        Some("number") => {
            let n = value.as_f64().ok_or(Error::Response)?;
            if !n.is_finite()
                || n < schema["minimum"].as_f64().ok_or(Error::Response)?
                || n > schema["maximum"].as_f64().ok_or(Error::Response)?
            {
                return Err(Error::Response);
            }
        }
        Some("boolean") if value.is_boolean() => {}
        Some("null") if value.is_null() => {}
        None if value.is_null() || value.is_string() => {}
        _ => return Err(Error::Response),
    }
    Ok(())
}
pub(super) fn output(r: &Request, value: &Value) -> Result<()> {
    if serde_json::to_vec(value)?.len() > MAX_OUTPUT_BYTES {
        return Err(Error::Response);
    }
    // Old v1 producers may omit the new nullable field. Do not relax any
    // other required field or unknown-field check.
    let mut compatible = value.clone();
    if r.mode == Mode::Distill {
        if let Some(obj) = compatible.as_object_mut() {
            let corrections = obj.entry("owner_corrections").or_insert_with(|| json!([]));
            // EX-274: an output from before reach existed keeps its
            // corrections in their project.
            for item in corrections.as_array_mut().into_iter().flatten() {
                if let Some(item) = item.as_object_mut() {
                    // Legacy responses are checked on this clone only.
                    item.entry("message").or_insert_with(|| json!(""));
                    item.entry("reach").or_insert_with(|| json!("project"));
                    item.entry("portable").or_insert_with(|| json!(false));
                }
            }
        }
    }
    if matches!(r.mode, Mode::Distill | Mode::Reflection | Mode::Guidance) {
        if let Some(facts) = compatible.get_mut("facts").and_then(Value::as_array_mut) {
            for fact in facts {
                if let Some(object) = fact.as_object_mut() {
                    object.entry("knowledge").or_insert(Value::Null);
                }
            }
        }
    }
    check(&schemas::schema(r.mode), &compatible)?;
    if r.mode == Mode::Usefulness {
        let n = value["score"].as_f64().ok_or(Error::Response)?;
        let valid = match value["verdict"].as_str() {
            Some("positive") => n >= 0.,
            Some("negative") => n <= 0.,
            Some("mixed") => (-0.5..=0.5).contains(&n),
            Some("unknown") => n == 0.,
            _ => false,
        };
        if !valid {
            return Err(Error::Response);
        }
    }
    let key = match r.mode {
        Mode::Entities => Some(("items", "items")),
        Mode::Quality | Mode::ReflectionQuality | Mode::Correction | Mode::PromotionAudit => {
            Some(("candidates", "results"))
        }
        _ => None,
    };
    if let Some((input, output)) = key {
        let expected = batch(&r.evidence, input, 50)?
            .iter()
            .map(|v| v["id"].as_str().unwrap())
            .collect::<BTreeSet<_>>();
        let values = value[output].as_array().ok_or(Error::Response)?;
        let actual = values
            .iter()
            .map(|v| v["id"].as_str().unwrap())
            .collect::<BTreeSet<_>>();
        if actual != expected || values.len() != actual.len() {
            return Err(Error::Response);
        }
        if r.mode == Mode::Correction {
            for v in values {
                let relation = v["relationship"].as_str().ok_or(Error::Response)?;
                if !v["reason"]
                    .as_str()
                    .ok_or(Error::Response)?
                    .starts_with(&format!("{relation}:"))
                    || (matches!(relation, "unrelated" | "unsure")
                        && v["score"].as_f64() != Some(0.0))
                {
                    return Err(Error::Response);
                }
            }
        }
    }
    if matches!(r.mode, Mode::Distill | Mode::Reflection | Mode::Guidance) {
        for fact in value["facts"].as_array().ok_or(Error::Response)? {
            if ["title", "content"]
                .iter()
                .any(|k| fact[k].as_str().is_none_or(|s| s.trim().is_empty()))
            {
                return Err(Error::Response);
            }
        }
    }
    if r.mode == Mode::Entities {
        for item in value["items"].as_array().ok_or(Error::Response)? {
            for entity in item["entities"].as_array().ok_or(Error::Response)? {
                if entity["name"].as_str().is_none_or(|s| s.trim().is_empty()) {
                    return Err(Error::Response);
                }
            }
        }
    }
    if secret(value) {
        return Err(Error::Response);
    }
    Ok(())
}
pub(super) fn secret(v: &Value) -> bool {
    secret_scoped(v, false)
}
fn secret_scoped(v: &Value, document: bool) -> bool {
    match v {
        // EX-228: a session part's content is its serialized handoff; check
        // its fields as capture admitted them, not the escaped JSON text.
        Value::String(s) => crate::memory::domain::embedded_handoff(s).map_or_else(
            || crate::memory::domain::raw_secret_signal(s).is_some(),
            |v| crate::memory::domain::handoff_secret_signal(&v).is_some(),
        ),
        Value::Array(a) => a.iter().any(secret),
        Value::Object(o) => o.iter().any(|(key, value)| {
            // Preserve the accepted document-ingestion fingerprint exception,
            // scoped to its three exact provenance fields and lower-case hex.
            if document
                && matches!(
                    key.as_str(),
                    "source_sha256" | "excerpt_sha256" | "document_fingerprint"
                )
            {
                if let Some(s) = value.as_str() {
                    let digest = if key == "document_fingerprint" {
                        s.strip_prefix("sha256:")
                    } else {
                        Some(s)
                    };
                    if digest.is_some_and(|d| {
                        d.len() == 64
                            && d.bytes()
                                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                    }) {
                        return false;
                    }
                }
            }
            secret_scoped(value, key == "document_ingest")
        }),
        _ => false,
    }
}

/// Diagnose a refused audit using only fixed categories. This is called after
/// response validation fails and never relaxes validation or retains text.
pub(super) fn audit_failure(input: &Value, value: &Value) -> &'static str {
    if input["mode"] != json!(Mode::PromotionAudit) {
        return "schema";
    }
    let Ok(r) = request(input) else {
        return "audit_request";
    };
    if serde_json::to_vec(value).map_or(true, |v| v.len() > MAX_OUTPUT_BYTES) {
        return "audit_output_size";
    }
    if check(&schemas::schema(r.mode), value).is_err() {
        return "audit_output_shape";
    }
    let expected = r.evidence["candidates"]
        .as_array()
        .expect("validated request")
        .iter()
        .map(|v| v["id"].as_str().expect("validated id"))
        .collect::<BTreeSet<_>>();
    let results = value["results"].as_array().expect("validated shape");
    let actual = results
        .iter()
        .map(|v| v["id"].as_str().expect("validated id"))
        .collect::<BTreeSet<_>>();
    if results.len() != actual.len() {
        return "audit_duplicate_ids";
    }
    if actual != expected {
        return "audit_candidate_ids";
    }
    if secret(value) {
        return "audit_secret_signal";
    }
    "schema"
}
