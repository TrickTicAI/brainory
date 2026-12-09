//! Claude-only audit wire format. The model judges required request-local
//! slots; only this adapter maps those slots back to immutable memory IDs.
use super::*;

fn slot(index: usize) -> String {
    format!("candidate_{}", index + 1)
}

pub(super) fn input(r: &Request) -> Result<(Value, Value)> {
    request(&json!(r))?;
    if r.mode != Mode::PromotionAudit {
        return Err(Error::Invalid);
    }
    let mut evidence = r.evidence.clone();
    let candidates = evidence["candidates"]
        .as_array_mut()
        .ok_or(Error::Invalid)?;
    let mut verdict = schemas::schema(r.mode)["properties"]["results"]["items"].clone();
    verdict["properties"].as_object_mut().unwrap().remove("id");
    verdict["required"]
        .as_array_mut()
        .unwrap()
        .retain(|v| v != "id");
    let mut properties = serde_json::Map::new();
    for (index, candidate) in candidates.iter_mut().enumerate() {
        let key = slot(index);
        candidate["id"] = json!(key);
        properties.insert(key, verdict.clone());
    }
    let required: Vec<_> = properties.keys().cloned().collect();
    let schema = json!({"type":"object","required":["results"],"additionalProperties":false,
        "properties":{"results":{"type":"object","required":required,
            "additionalProperties":false,"properties":properties}}});
    Ok((schema, evidence))
}

pub(super) fn output(r: &Request, value: &Value) -> std::result::Result<Value, &'static str> {
    let (schema, _) = input(r).map_err(|_| "audit_request")?;
    let results = value["results"].as_object().ok_or("audit_output_shape")?;
    let candidates = r.evidence["candidates"].as_array().ok_or("audit_request")?;
    if results.len() != candidates.len()
        || (0..candidates.len()).any(|i| !results.contains_key(&slot(i)))
    {
        return Err("audit_candidate_ids");
    }
    validate::check(&schema, value).map_err(|_| "audit_output_shape")?;
    let mapped: Vec<_> = candidates
        .iter()
        .enumerate()
        .map(|(index, candidate)| {
            let mut verdict = results[&slot(index)].clone();
            verdict["id"] = candidate["id"].clone();
            verdict
        })
        .collect();
    Ok(json!({"results":mapped}))
}

/// serde_json::Value otherwise keeps only the last duplicate object key.
/// Validate uniqueness recursively before interpreting any audit verdict.
pub(super) fn unique_keys(bytes: &[u8]) -> serde_json::Result<()> {
    use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
    struct Unique;
    impl<'de> Deserialize<'de> for Unique {
        fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
            d.deserialize_any(Self)
        }
    }
    impl<'de> Visitor<'de> for Unique {
        type Value = Self;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("JSON with unique object keys")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> std::result::Result<Self, M::Error> {
            let mut keys = BTreeSet::new();
            while let Some(key) = map.next_key::<String>()? {
                if !keys.insert(key) {
                    return Err(de::Error::custom("duplicate object key"));
                }
                map.next_value::<Unique>()?;
            }
            Ok(self)
        }
        fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> std::result::Result<Self, S::Error> {
            while seq.next_element::<Unique>()?.is_some() {}
            Ok(self)
        }
        fn visit_bool<E: de::Error>(self, _: bool) -> std::result::Result<Self, E> {
            Ok(self)
        }
        fn visit_i64<E: de::Error>(self, _: i64) -> std::result::Result<Self, E> {
            Ok(self)
        }
        fn visit_u64<E: de::Error>(self, _: u64) -> std::result::Result<Self, E> {
            Ok(self)
        }
        fn visit_f64<E: de::Error>(self, _: f64) -> std::result::Result<Self, E> {
            Ok(self)
        }
        fn visit_str<E: de::Error>(self, _: &str) -> std::result::Result<Self, E> {
            Ok(self)
        }
        fn visit_unit<E: de::Error>(self) -> std::result::Result<Self, E> {
            Ok(self)
        }
    }
    serde_json::from_slice::<Unique>(bytes).map(|_| ())
}
