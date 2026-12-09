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
pub(super) fn schema(vendor: Vendor, mut schema: Value) -> Value {
    rewrite(vendor, &mut schema);
    schema
}
fn rewrite(vendor: Vendor, v: &mut Value) {
    match v {
        Value::Object(o) => {
            // A property may itself be named like a keyword; only schema
            // objects, which carry a type, lose keywords.
            if o.contains_key("type") {
                for key in dropped(vendor) {
                    o.remove(*key);
                }
                if vendor == Vendor::Gemini {
                    nullable_enum(o);
                }
            }
            for child in o.values_mut() {
                rewrite(vendor, child);
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|child| rewrite(vendor, child)),
        _ => {}
    }
}
/// Gemini takes enums of strings and numbers only. A nullable enum becomes
/// the equivalent choice between the named values and null.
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
