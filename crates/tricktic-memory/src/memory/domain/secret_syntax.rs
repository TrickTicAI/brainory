//! Credential syntax shared with the installed Python redactor. The same
//! fixture corpus exercises both implementations; no caller text is diagnostic.
use regex::Regex;
use serde::Deserialize;
use std::sync::LazyLock;

#[derive(Deserialize)]
struct Patterns {
    assignment: String,
    negated_prefix: String,
    reference: String,
    bearer: String,
    private_key: String,
}
struct Rules {
    assignment: Regex,
    negated_prefix: Regex,
    reference: Regex,
    bearer: Regex,
    private_key: Regex,
}
static RULES: LazyLock<Rules> = LazyLock::new(|| {
    let p: Patterns = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../clients/agent/capture/secret-syntax.json"
    )))
    .expect("bundled secret syntax");
    Rules {
        assignment: Regex::new(&p.assignment).expect("assignment syntax"),
        negated_prefix: Regex::new(&p.negated_prefix).expect("negation syntax"),
        reference: Regex::new(&p.reference).expect("reference syntax"),
        bearer: Regex::new(&p.bearer).expect("bearer syntax"),
        private_key: Regex::new(&p.private_key).expect("private key syntax"),
    }
});

fn has_value(value: &str) -> bool {
    let value = value.trim_matches(['\'', '"', '`']);
    !value.is_empty() && !RULES.reference.is_match(value)
}

pub(super) fn signal(text: &str) -> Option<&'static str> {
    if RULES.private_key.is_match(text) {
        return Some("private key block");
    }
    let mut offset = 0;
    while let Some(capture) = RULES.assignment.captures_at(text, offset) {
        offset = capture.name("value").expect("value").start();
        // Negated prose with a colon introduces an explanation, not a value.
        // Equals assignments and all other matches are still checked, including
        // a credential later in the same sentence or inside the explanation.
        let start = capture.get(0).expect("match").start();
        if &capture["separator"] == ":" && RULES.negated_prefix.is_match(&text[..start]) {
            continue;
        }
        if has_value(&capture["value"]) {
            return Some("credential assignment");
        }
    }
    if RULES
        .bearer
        .captures_iter(text)
        .any(|c| has_value(&c["value"]))
    {
        return Some("bearer token");
    }
    None
}
