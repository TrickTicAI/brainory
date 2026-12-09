//! Write-time secret backstop extracted from Metrix 2f02e08c
//! crates/memory/src/lib.rs and crates/events/src/lib.rs. Kept local, with no
//! event/database crate dependency. Fixture history import does not rewrite data.
use super::{Invalid, Record};
use serde_json::Value;
const DOCUMENT_INGEST_METADATA_KEY: &str = "document_ingest";

pub fn validate_owner_edit(record: &Record) -> Result<(), Invalid> {
    if [&record.title, &record.summary, &record.content]
        .into_iter()
        .any(|s| raw_secret_signal(s).is_some())
        || record
            .entity_label
            .as_deref()
            .is_some_and(|s| raw_secret_signal(s).is_some())
        || json_contains_raw_secret(&record.tags)
        || json_contains_raw_secret(&record.metadata)
        || record.extensions.values().any(json_contains_raw_secret)
    {
        return Err(Invalid("secret_prohibited"));
    }
    Ok(())
}

const PREFIX_STYLE_SECRET_SIGNALS: &[(&str, &str, usize)] = &[
    ("github_pat_", "github token", 16),
    ("ghp_", "github token", 16),
    ("gho_", "github token", 16),
    ("sk-", "provider key", 16),
];

pub(in crate::memory) fn raw_secret_signal(content: &str) -> Option<&'static str> {
    let lower = content.to_ascii_lowercase();
    if let Some(signal) = prefix_style_secret_signal(&lower) {
        return Some(signal);
    }
    super::secret_syntax::signal(content).or_else(|| gitleaks_style_secret_signal(content))
}

fn prefix_style_secret_signal(lower: &str) -> Option<&'static str> {
    PREFIX_STYLE_SECRET_SIGNALS
        .iter()
        .find_map(|(prefix, label, minimum_tail_len)| {
            lower
                .match_indices(prefix)
                .any(|(index, _)| {
                    is_token_boundary(lower, index)
                        && has_plausible_base62_tail(lower, index + prefix.len(), *minimum_tail_len)
                })
                .then_some(*label)
        })
}

fn is_token_boundary(content: &str, index: usize) -> bool {
    index == 0
        || content[..index]
            .chars()
            .next_back()
            .is_none_or(|ch| !ch.is_alphanumeric())
}

fn has_plausible_base62_tail(content: &str, tail_start: usize, minimum_len: usize) -> bool {
    content
        .get(tail_start..)
        .and_then(|tail| tail.as_bytes().get(..minimum_len))
        .is_some_and(|tail| tail.iter().all(u8::is_ascii_alphanumeric))
}

fn gitleaks_style_secret_signal(content: &str) -> Option<&'static str> {
    let lower = content.to_ascii_lowercase();
    if contains_db_credential_url(&lower) {
        return Some("credential url");
    }

    for token in secret_scan_tokens(content) {
        if looks_like_aws_access_key(token) {
            return Some("aws access key");
        }
        if looks_like_google_api_key(token) {
            return Some("google api key");
        }
        if looks_like_slack_token(token) {
            return Some("slack token");
        }
        if looks_like_jwt(token) {
            return Some("jwt");
        }
        if entropy_parts(token).any(looks_like_high_entropy_hex) {
            return Some("high entropy hex token");
        }
        if entropy_parts(token).any(looks_like_high_entropy_base64) {
            return Some("high entropy base64 token");
        }
    }
    None
}

fn contains_db_credential_url(lower: &str) -> bool {
    const SCHEMES: &[&str] = &[
        "postgres://",
        "postgresql://",
        "mysql://",
        "mariadb://",
        "mongodb://",
        "redis://",
    ];
    SCHEMES.iter().any(|scheme| {
        lower.find(scheme).is_some_and(|idx| {
            let rest = &lower[idx + scheme.len()..];
            let authority = rest
                .split(['/', '?', '#', ' ', '\n', '\r', '\t'])
                .next()
                .unwrap_or_default();
            authority
                .split_once('@')
                .and_then(|(userinfo, _)| userinfo.split_once(':'))
                .is_some_and(|(_, password)| !password.trim().is_empty())
        })
    })
}

fn secret_scan_tokens(content: &str) -> impl Iterator<Item = &str> {
    content.split(|ch: char| {
        !(ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/' | '+' | '='))
    })
}

/// The pieces of a scan token that the entropy checks judge on their own.
/// A whole `LD_LIBRARY_PATH=/opt/pg/lib/x86_64-linux-gnu` mixes case and
/// digits across many distinct characters, so it scored as an encoded key and
/// rejected an ordinary setup fact. An env-style `NAME=` is judged apart from
/// its value, and a filesystem path one segment at a time, so a secret inside
/// either still has to stand out by itself. Base64 padding never splits off a
/// bare name (the remaining `=` is empty), and `+` or `=` in a segment keeps
/// the value whole, as base64 would.
fn entropy_parts(token: &str) -> impl Iterator<Item = &str> {
    let (name, value) = match token.split_once('=') {
        Some((name, value)) if is_env_name(name) && !value.trim_start_matches('=').is_empty() => {
            (Some(name), value)
        }
        _ => (None, token),
    };
    let segments = is_path_like(value).then(|| value.split('/').filter(|s| !s.is_empty()));
    let whole = segments.is_none().then_some(value);
    name.into_iter()
        .chain(whole)
        .chain(segments.into_iter().flatten())
}

fn is_env_name(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_')
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn is_path_like(value: &str) -> bool {
    let rest = ["/", "~/", "./", "../"]
        .iter()
        .find_map(|root| value.strip_prefix(root));
    rest.is_some_and(|rest| {
        rest.split('/').filter(|s| !s.is_empty()).count() >= 2
            && rest
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '/' | '.' | '_' | '-'))
    })
}

fn looks_like_aws_access_key(token: &str) -> bool {
    token.len() == 20
        && matches!(&token[..4], "AKIA" | "ASIA")
        && token
            .chars()
            .all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit())
}

fn looks_like_google_api_key(token: &str) -> bool {
    token.len() >= 35
        && token.starts_with("AIza")
        && token
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
}

fn looks_like_slack_token(token: &str) -> bool {
    let prefixes = ["xoxb-", "xoxp-", "xoxa-", "xoxr-"];
    prefixes.iter().any(|prefix| token.starts_with(prefix)) && token.len() >= 20
}

fn looks_like_jwt(token: &str) -> bool {
    let mut parts = token.split('.');
    let Some(header) = parts.next() else {
        return false;
    };
    let Some(payload) = parts.next() else {
        return false;
    };
    let Some(signature) = parts.next() else {
        return false;
    };
    parts.next().is_none()
        && header.starts_with("eyJ")
        && [header, payload, signature]
            .iter()
            .all(|part| part.len() >= 8 && part.chars().all(is_base64_url_char))
}

fn looks_like_high_entropy_hex(token: &str) -> bool {
    token.len() >= 64
        && token.chars().all(|ch| ch.is_ascii_hexdigit())
        && shannon_entropy(token) >= 3.6
}

fn looks_like_high_entropy_base64(token: &str) -> bool {
    token.len() >= 40
        && token.chars().all(is_base64ish_char)
        && token.chars().any(|ch| ch.is_ascii_lowercase())
        && token.chars().any(|ch| ch.is_ascii_uppercase())
        && token.chars().any(|ch| ch.is_ascii_digit())
        && shannon_entropy(token) >= 4.3
}

fn is_base64_url_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-')
}

fn is_base64ish_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '+' | '/' | '=')
}

fn shannon_entropy(value: &str) -> f64 {
    let mut counts = [0usize; 256];
    let mut len = 0usize;
    for byte in value.bytes() {
        counts[usize::from(byte)] += 1;
        len += 1;
    }
    if len == 0 {
        return 0.0;
    }
    counts
        .iter()
        .filter(|count| **count > 0)
        .map(|count| {
            let p = *count as f64 / len as f64;
            -p * p.log2()
        })
        .sum()
}

/// EX-228: a captured handoff is screened field by field at admission
/// (capture's `screen`: every key and string). Its serialized JSON must be
/// screened the same way: there a line break is the two characters `\n`, so
/// a line ending in "token:" followed by any next line reads as a credential
/// assignment and the whole session part was refused. A secret in any field
/// is still found.
pub(in crate::memory) fn handoff_secret_signal(value: &Value) -> Option<&'static str> {
    match value {
        Value::String(s) => raw_secret_signal(s),
        Value::Array(values) => values.iter().find_map(handoff_secret_signal),
        // A field named like a credential holding a value is still one.
        Value::Object(values) => values.iter().find_map(|(key, value)| {
            raw_secret_signal(key)
                .or_else(|| match value {
                    Value::String(v) => raw_secret_signal(&format!("{key}: {v}")),
                    _ => None,
                })
                .or_else(|| handoff_secret_signal(value))
        }),
        _ => None,
    }
}
/// A string that is a serialized captured handoff (a JSON object), parsed.
pub(in crate::memory) fn embedded_handoff(s: &str) -> Option<Value> {
    if !s.trim_start().starts_with('{') {
        return None;
    }
    serde_json::from_str::<Value>(s)
        .ok()
        .filter(Value::is_object)
}

fn json_contains_raw_secret(value: &Value) -> bool {
    json_contains_raw_secret_scoped(value, false)
}

/// The fail-closed backstop must agree with the redactor about what a secret
/// is: `redact_working_set_json` deliberately keeps document-ingestion content
/// digests, so scanning them here would reject every ingested excerpt instead.
/// `document_ingest` is true only while scanning the direct children of a
/// `document_ingest` object, and the exemption is the same three-field,
/// exact-`^[0-9a-f]{64}$` shape justified on `is_document_ingest_digest`.
fn json_contains_raw_secret_scoped(value: &Value, document_ingest: bool) -> bool {
    match value {
        Value::String(value) => raw_secret_signal(value).is_some(),
        Value::Array(values) => values
            .iter()
            .any(|value| json_contains_raw_secret_scoped(value, false)),
        Value::Object(values) => values.iter().any(|(key, value)| {
            if document_ingest
                && matches!(value, Value::String(text) if is_document_ingest_digest(key, text))
            {
                return false;
            }
            json_contains_raw_secret_scoped(value, key == DOCUMENT_INGEST_METADATA_KEY)
        }),
        _ => false,
    }
}

fn is_document_ingest_digest(field: &str, value: &str) -> bool {
    let digest = match field {
        "source_sha256" | "excerpt_sha256" => value,
        "document_fingerprint" => match value.strip_prefix("sha256:") {
            Some(digest) => digest,
            None => return false,
        },
        _ => return false,
    };
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}
