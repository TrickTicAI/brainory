//! Each vendor's schema-constrained output accepts a different subset of JSON
//! Schema and rejects the rest with an error. The mode schemas stay the single
//! source; the keywords a vendor does not accept are removed for that vendor
//! only. The local validators still enforce every limit on the reply.
use super::*;

/// Keywords removed before the schema is sent. From each vendor's
/// structured-output documentation as read on 11 October 2026.
fn dropped(vendor: Vendor) -> &'static [&'static str] {
    match vendor {
        Vendor::OpenAi | Vendor::Gemini => &["maxLength"],
        // xAI accepts every keyword the mode schemas use.
        Vendor::Grok => &[],
        Vendor::Anthropic => &["maxLength", "maxItems", "minimum", "maximum"],
    }
}
pub(super) fn schema(vendor: Vendor, mode: Mode) -> Value {
    let mut schema = match vendor {
        Vendor::Anthropic => schemas::anthropic_schema(mode),
        _ => schemas::schema(mode),
    };
    rewrite(vendor, &mut schema);
    schema
}

fn rewrite(vendor: Vendor, schema: &mut Value) {
    let Some(node) = schema.as_object_mut() else {
        return;
    };
    for key in dropped(vendor) {
        node.remove(*key);
    }
    if matches!(vendor, Vendor::Gemini | Vendor::Anthropic) {
        nullable_enum(node);
    }
    // Walk schema positions only. A property may itself be named "type" or
    // "maximum", and a schema under anyOf need not have a type of its own.
    if let Some(fields) = node.get_mut("properties").and_then(Value::as_object_mut) {
        for field in fields.values_mut() {
            rewrite(vendor, field);
        }
    }
    if let Some(items) = node.get_mut("items") {
        rewrite(vendor, items);
    }
    if let Some(variants) = node.get_mut("anyOf").and_then(Value::as_array_mut) {
        for variant in variants {
            rewrite(vendor, variant);
        }
    }
}

/// Render nullable string enums as a choice between a string enum and null,
/// avoiding mixed-type enum members in the provider's grammar.
fn nullable_enum(o: &mut serde_json::Map<String, Value>) {
    let Some(values) = o.get("enum").and_then(Value::as_array) else {
        return;
    };
    if !values.iter().any(Value::is_null) {
        return;
    }
    let named: Vec<Value> = values.iter().filter(|v| !v.is_null()).cloned().collect();
    o.remove("enum");
    o.remove("type");
    o.insert(
        "anyOf".into(),
        json!([{"type":"string","enum":named},{"type":"null"}]),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// Check the subset used by this service against Anthropic's documented
    /// structured-output limits. Return counts of optional fields and unions.
    fn check(node: &Value) -> (usize, usize) {
        let node = node.as_object().expect("schema node");
        for key in node.keys() {
            assert!(
                matches!(
                    key.as_str(),
                    "type"
                        | "enum"
                        | "anyOf"
                        | "properties"
                        | "required"
                        | "additionalProperties"
                        | "items"
                        | "description"
                ),
                "{key}"
            );
        }
        if let Some(variants) = node.get("anyOf") {
            assert!(node
                .keys()
                .all(|k| matches!(k.as_str(), "anyOf" | "description")));
            return variants
                .as_array()
                .unwrap()
                .iter()
                .map(check)
                .fold((0, 1), |(o, u), (x, y)| (o + x, u + y));
        }
        let kind = node["type"].as_str().expect("unions use standalone anyOf");
        if let Some(values) = node.get("enum") {
            assert_eq!(kind, "string");
            assert!(values.as_array().unwrap().iter().all(Value::is_string));
        }
        match kind {
            "object" => {
                assert_eq!(node["additionalProperties"], false);
                let fields = node["properties"].as_object().unwrap();
                let required: BTreeSet<_> = node["required"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|name| name.as_str().unwrap())
                    .collect();
                assert!(required.iter().all(|name| fields.contains_key(*name)));
                fields
                    .values()
                    .map(check)
                    .fold((fields.len() - required.len(), 0), |(o, u), (x, y)| {
                        (o + x, u + y)
                    })
            }
            "array" => check(&node["items"]),
            "string" | "number" | "integer" | "boolean" | "null" => (0, 0),
            other => panic!("unsupported type {other}"),
        }
    }

    #[test]
    fn every_mode_emits_only_supported_anthropic_schema_keywords() {
        for mode in Mode::ALL.into_iter().chain([
            Mode::BoundedRecall,
            Mode::TaskStartChoice,
            Mode::Guidance,
        ]) {
            let wire = schema(Vendor::Anthropic, mode);
            let (optional, unions) = check(&wire);
            assert!(
                optional <= 24 && unions <= 16,
                "{mode:?}: {optional} optional, {unions} unions"
            );
            if mode == Mode::Entities {
                let kind = wire
                    .pointer(
                        "/properties/items/items/properties/entities/items/properties/kind/anyOf",
                    )
                    .unwrap();
                assert_eq!(kind[1], json!({"type":"null"}));
                assert!(kind[0]["enum"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("person")));
            }
        }

        // Strip keywords on a typeless schema, never field names.
        let mut node = json!({"anyOf":[{"type":"object","properties":{"maximum":{"type":"number","maximum":1}},
            "required":["maximum"],"additionalProperties":false}],"maxItems":3});
        rewrite(Vendor::Anthropic, &mut node);
        assert!(node.get("maxItems").is_none());
        assert_eq!(
            node["anyOf"][0]["properties"]["maximum"],
            json!({"type":"number"})
        );
    }
}
