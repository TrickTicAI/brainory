//! Current ADR-111 content guards. Identifiers are evidence, never placeholders.
use regex_automata::meta::Regex;
use std::sync::OnceLock;
fn patterns() -> &'static [Regex] {
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    PATTERNS.get_or_init(|| [
        r"(?i)\b(?:pull\s+request|pr)\s*#?\s*\d+\b",
        r"#\d+\b",
        r"(?i)\b(?:19|20)\d{2}[-/](?:0?[1-9]|1[0-2])[-/](?:0?[1-9]|[12]\d|3[01])\b",
        r"(?i)\b(?:jan(?:uary)?|feb(?:ruary)?|mar(?:ch)?|apr(?:il)?|may|jun(?:e)?|jul(?:y)?|aug(?:ust)?|sep(?:tember)?|oct(?:ober)?|nov(?:ember)?|dec(?:ember)?)\s+\d{1,2}(?:,\s*\d{4})?\b",
        r"(?i)\b[0-9a-f]{7,40}\b",
        r"\b[A-Z][A-Z0-9]{1,15}(?:-[A-Z0-9]{1,24})+\b",
        r"(?i)\b(?:version\s+|v)\d+(?:\.\d+){0,3}(?:[-+][0-9a-z.-]+)?\b",
        r"\b\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?\b",
    ].into_iter().map(|p|Regex::new(p).expect("constant source pattern")).collect())
}
pub(super) fn identifiers(s: &str) -> (Vec<String>, bool) {
    let mut stripped = s.to_owned();
    let mut identifiers = vec![];
    for (index, pattern) in patterns().iter().enumerate() {
        for m in pattern.find_iter(s) {
            let text = &s[m.range()];
            if index != 4 || text.chars().any(|c| c.is_ascii_digit()) {
                identifiers.push(text.to_owned());
            }
        }
        let mut replaced = String::with_capacity(stripped.len());
        let mut after = 0;
        for m in pattern.find_iter(stripped.as_str()) {
            replaced.push_str(&stripped[after..m.start()]);
            let text = &stripped[m.range()];
            if index == 4 && !text.chars().any(|c| c.is_ascii_digit()) {
                replaced.push_str(text);
            } else {
                replaced.push(' ');
            }
            after = m.end();
        }
        replaced.push_str(&stripped[after..]);
        stripped = replaced;
    }
    identifiers.sort();
    identifiers.dedup();
    let original = s.chars().filter(|c| c.is_alphanumeric()).count();
    let remaining = stripped.chars().filter(|c| c.is_alphanumeric()).count();
    let mostly = !identifiers.is_empty()
        && (remaining < 12 || remaining.saturating_mul(100) < original.saturating_mul(40));
    (identifiers, mostly)
}
pub(super) fn rejected(content: &str) -> Option<&'static str> {
    if [
        "the pull request",
        "the tracked reference",
        "the observed period",
        "the source revision",
        "the tracked work item",
        "the applicable version",
    ]
    .iter()
    .any(|p| content.to_ascii_lowercase().contains(p))
    {
        Some("placeholder_corruption")
    } else if identifiers(content).1 {
        Some("mostly_transient_identifiers")
    } else {
        None
    }
}
