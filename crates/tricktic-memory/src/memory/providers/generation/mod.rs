//! Explicit generation transports. Domain writes stay with their owners.
use super::registry::{adapters, Error, Providers, Result};
use memory_protocol::memory::providers::{
    generation::{Fallback, Mode, Request, Retention},
    Capability, Cost, Model, Placement, Surface,
};
use serde_json::{json, Value};
use std::{collections::BTreeSet, sync::Arc, time::Duration};
pub mod artifacts;
mod codex;
mod fallback;
mod http;
mod live;
pub(in crate::memory::providers) mod policy;
mod prompts;
mod readiness;
mod repair;
mod reset;
mod resolver;
mod schemas;
mod subscription;
mod validate;
mod vendors;
mod wire;
mod worker;
pub use codex::{CodexSubscription, PROVIDER as CODEX_PROVIDER, SOURCE as CODEX_SOURCE};
pub use http::{Contract, OpenRouter};
pub use live::{OpenRouterLive, CATALOG as LIVE_CATALOG, PROVIDER as LIVE_PROVIDER};
pub use resolver::BoundGeneration;
pub use subscription::{
    offered as subscription_model, ClaudeLogin, ClaudeSubscription, LoginRefusal,
    PROVIDER as SUBSCRIPTION_PROVIDER,
};
pub use vendors::{Reasoning, Vendor, VendorGeneration, VendorModels};
pub const MAX_INPUT_BYTES: usize = 24_576;
/// EX-202: the Writer reads one part of a session's conversation (up to
/// 32,000 bytes) with its working set, and the Judge reads that same source
/// beside one fact. The automatic conflict check also reads that evidence.
pub const MAX_SESSION_INPUT_BYTES: usize = 131_072;
/// The largest provider payload (instructions, schema and input) per mode.
pub fn max_payload_bytes(mode: Mode) -> usize {
    if session_source(mode) {
        MAX_SESSION_INPUT_BYTES + 32_768
    } else {
        32_768
    }
}
fn session_conflict_check(r: &Request) -> bool {
    r.mode == Mode::Correction && r.evidence["conflict_check_sources"].is_array()
}

fn request_payload_limit(r: &Request) -> usize {
    if session_conflict_check(r) {
        // Providers embed the serialized evidence in a JSON string. Each
        // input byte can need a second escape, plus the schema and prompt.
        2 * MAX_SESSION_INPUT_BYTES + 32_768
    } else {
        max_payload_bytes(r.mode)
    }
}

/// The largest model input a request may carry: a session's Writer
/// or Judge (including its conflict check) takes the session limit.
pub fn input_limit(input: &Value) -> usize {
    match serde_json::from_value::<Request>(input.clone()) {
        Ok(r) if session_source(r.mode) || session_conflict_check(&r) => MAX_SESSION_INPUT_BYTES,
        _ => 32_768,
    }
}
fn session_source(mode: Mode) -> bool {
    matches!(mode, Mode::Distill | Mode::Quality | Mode::Guidance)
}
pub const MAX_OUTPUT_BYTES: usize = 65_536;
pub const BATCH_SIZE: usize = 10;
pub const MAX_TIMEOUT_MS: u32 = 180_000;
pub const WORKER_WINDOW: Duration = Duration::from_secs(190);

pub fn request(value: &Value) -> Result<Request> {
    let size = serde_json::to_vec(value)?.len();
    let r: Request = serde_json::from_value(value.clone())?;
    if size
        > if session_source(r.mode) || session_conflict_check(&r) {
            MAX_SESSION_INPUT_BYTES
        } else {
            MAX_INPUT_BYTES
        }
    {
        return Err(Error::Invalid);
    }
    if r.schema_revision != r.mode.schema_revision()
        || !r.evidence.is_object()
        || validate::secret(&r.evidence)
        || (r.fallback == Fallback::Heuristic
            && !matches!(
                r.mode,
                Mode::Quality | Mode::ReflectionQuality | Mode::PromotionAudit
            ))
    {
        return Err(Error::Invalid);
    }
    let e = &r.evidence;
    match r.mode {
        // EX-185: one task start's offer, at most ten records.
        Mode::TaskStartChoice
            if e["task"]
                .as_str()
                .is_none_or(|s| s.trim().is_empty() || s.len() > 4000)
                || e["records"].as_array().is_none_or(|v| v.len() > 10) =>
        {
            return Err(Error::Invalid)
        }
        Mode::BoundedRecall
            if e["task"]
                .as_str()
                .is_none_or(|s| s.trim().is_empty() || s.len() > 4000) =>
        {
            return Err(Error::Invalid)
        }
        Mode::Distill | Mode::Guidance if e.as_object().is_none_or(|o| o.is_empty()) => {
            return Err(Error::Invalid)
        }
        Mode::Reflection => {
            batch(e, "items", 50)?;
        }
        Mode::Entities => {
            batch(e, "items", 50)?;
        }
        Mode::Quality | Mode::ReflectionQuality | Mode::Correction | Mode::PromotionAudit => {
            let values = batch(e, "candidates", BATCH_SIZE)?;
            if values.is_empty() {
                return Err(Error::Invalid);
            }
            if r.mode == Mode::Correction
                && values
                    .iter()
                    .any(|v| !v.get("correction_target").is_some_and(Value::is_object))
            {
                return Err(Error::Invalid);
            }
        }
        Mode::Usefulness
            if !["memory", "run", "injection"]
                .iter()
                .all(|k| e.get(k).is_some_and(Value::is_object)) =>
        {
            return Err(Error::Invalid)
        }
        _ => {}
    }
    Ok(r)
}
pub(super) fn batch<'a>(e: &'a Value, key: &str, limit: usize) -> Result<&'a Vec<Value>> {
    let values = e.get(key).and_then(Value::as_array).ok_or(Error::Invalid)?;
    let mut ids = BTreeSet::new();
    if values.len() > limit {
        return Err(Error::Invalid);
    }
    for v in values {
        let id = v.get("id").and_then(Value::as_str).ok_or(Error::Invalid)?;
        if id.is_empty() || id.len() > 200 || !ids.insert(id) {
            return Err(Error::Invalid);
        }
    }
    Ok(values)
}
pub fn response(input: &Value, value: &Value) -> Result<()> {
    let r = request(input)?;
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Reply {
        output: Value,
    }
    let reply: Reply = serde_json::from_value(value.clone())?;
    validate::output(&r, &reply.output)
}
pub fn synthetic(mode: Mode) -> Value {
    let candidate = json!({"id":"setup","title":"Synthetic","summary":"Synthetic","content":"Synthetic connection check.","correction_target":{"content":"Synthetic previous assertion."}});
    let evidence = match mode {
        Mode::BoundedRecall => {
            json!({"task":"Synthetic bounded recall probe","records":[],"result":null})
        }
        Mode::TaskStartChoice => {
            json!({"task":"Synthetic task-start choice probe","records":[{"id":"setup","revision":1,"content":"Synthetic connection check."}]})
        }
        Mode::Distill | Mode::Guidance => {
            json!({"content":"Synthetic connection check, with no durable fact."})
        }
        Mode::Reflection | Mode::Entities => json!({"items":[candidate]}),
        Mode::Usefulness => json!({"memory":candidate,"run":{},"injection":{}}),
        _ => json!({"candidates":[candidate],"counterexamples":[]}),
    };
    json!(Request::new(mode, evidence))
}
pub fn worker_kind(kind: &str) -> bool {
    matches!(
        kind,
        "memory.consolidate"
            | "memory.reflect"
            | "memory.entities"
            | "memory.usefulness_judge"
            | "memory.candidate_judge"
            | "memory.agent_write_judge"
            | "memory.auto_promotion_audit"
    )
}
/// Audit/quality callers commit one chunk per worker checkpoint. Each chunk
/// carries its own effect identity, deadline and exact expected candidate ids.
pub fn batches(mode: Mode, evidence: Value) -> Result<Vec<Request>> {
    let key = match mode {
        Mode::Entities => "items",
        Mode::Quality | Mode::ReflectionQuality | Mode::Correction | Mode::PromotionAudit => {
            "candidates"
        }
        _ => return Err(Error::Invalid),
    };
    let values = batch(&evidence, key, 200)?;
    let mut requests = Vec::new();
    for chunk in values.chunks(if mode == Mode::Entities {
        50
    } else {
        BATCH_SIZE
    }) {
        let mut e = evidence.clone();
        e[key] = json!(chunk);
        let r = Request::new(mode, e);
        request(&json!(r))?;
        requests.push(r);
    }
    Ok(requests)
}
#[cfg(test)]
pub(crate) fn fake_output(input: &Value) -> Value {
    let r = request(input).expect("typed fixture input");
    match r.mode {
        Mode::BoundedRecall => {
            json!({"action":"abstain","query":"","id":"","relation":"","ids":[]})
        }
        Mode::TaskStartChoice => json!({"use":[]}),
        Mode::Distill | Mode::Reflection | Mode::Guidance => json!({"facts":[]}),
        Mode::Entities => {
            json!({"items":r.evidence["items"].as_array().unwrap().iter().map(|v|json!({"id":v["id"],"entities":[]})).collect::<Vec<_>>()})
        }
        Mode::Usefulness => json!({"verdict":"unknown","score":0,"reason":"Insufficient evidence"}),
        mode => json!({"results":r.evidence["candidates"].as_array().unwrap().iter().map(|v|{
            let mut o=json!({"id":v["id"],"score":0,"reason":"Not established"});
            if mode==Mode::Correction{o["relationship"]=json!("unsure");o["reason"]=json!("unsure: missing evidence");}
            if mode==Mode::PromotionAudit{o["approved"]=json!(false);}
            o
        }).collect::<Vec<_>>()}),
    }
}

#[cfg(test)]
mod tests;

/// Credential-free identity of a model validated by provider admission.
pub(crate) fn identity(model: &Model) -> Value {
    json!({"provider":model.provider,"model":model.model,"revision":model.model_revision,
        "catalog_revision":model.catalog_revision})
}
/// Fingerprint the exact current prompt; old labels without this field remain unknown.
pub(crate) fn rubric_sha256(mode: Mode) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(prompts::prompt(mode).as_bytes()))
}
/// Judgment consumers must never replace missing call provenance with config.
pub(crate) fn validate_identity(identity: &Value) -> Result<()> {
    if ["provider", "model", "revision"]
        .iter()
        .any(|k| identity[k].as_str().is_none_or(str::is_empty))
    {
        return Err(Error::Response);
    }
    Ok(())
}

/// A different transport or contract revision does not make an independent
/// model. Normalize the vendor namespaces and Claude spelling used by the
/// installed direct/subscription adapters and OpenRouter's catalog.
pub(crate) fn same_model(a: &str, b: &str) -> bool {
    fn name(value: &str) -> String {
        let value = ["anthropic/", "openai/", "google/", "x-ai/"]
            .into_iter()
            .find_map(|prefix| value.strip_prefix(prefix))
            .unwrap_or(value);
        if value.starts_with("claude-") {
            let value = value.replace('.', "-");
            if let Some((base, date)) = value.rsplit_once('-') {
                if date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()) {
                    return base.to_owned();
                }
            }
            value
        } else {
            value.to_owned()
        }
    }
    name(a) == name(b)
}

/// Conservative visible-token accounting for the bounded recall mode, including
/// the system rubric and response schema. Provider-internal reasoning is opaque.
pub(in crate::memory) fn bounded_recall_input_bytes(input: &Value) -> Result<usize> {
    let r = request(input)?;
    if !r.mode.recall_time() {
        return Err(Error::Invalid);
    }
    Ok(serde_json::to_vec(input)?.len()
        + prompts::prompt(r.mode).len()
        + serde_json::to_vec(&schemas::schema(r.mode))?.len()
        + 512)
}

/// Reject the same inputs as the bounded generation path, retaining a
/// content-free reason for the task-start receipt.
pub(in crate::memory) fn check_chooser_input(
    input: &Value,
) -> std::result::Result<(), &'static str> {
    match bounded_recall_input_bytes(input) {
        Ok(size) if size <= 24000 => Ok(()),
        Ok(_) => Err("input_too_large"),
        Err(_) if validate::secret(&input["evidence"]) => Err("egress_secret_check"),
        Err(_) => Err("invalid_input"),
    }
}

#[cfg(test)]
mod independence_tests {
    #[test]
    fn transports_and_revisions_do_not_make_independent_models() {
        assert!(super::same_model("gpt-5.6-luna", "openai/gpt-5.6-luna"));
        assert!(super::same_model(
            "claude-haiku-4-5-20251001",
            "anthropic/claude-haiku-4.5"
        ));
        assert!(!super::same_model("claude-haiku-5-5", "claude-sonnet-5-5"));
    }
}
