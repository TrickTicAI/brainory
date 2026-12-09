//! Bounded lexical terms. This is candidate construction, never authorization
//! or automatic-injection calibration. Keep the original query for providers.
use std::collections::HashSet;

pub const MAX_TERMS: usize = 64;
pub const MAX_EXPANSIONS: usize = 16;

/// Keep Unicode words and whole symbols, with camel-case components as extra
/// evidence. SQL's simple parser splits underscores; matching both forms here
/// also lets `cache_key` and `cache key` share lexical evidence.
pub fn tokens(input: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for word in input.split(|c: char| !c.is_alphanumeric() && c != '_') {
        if word.chars().count() < 2 {
            continue;
        }
        let mut add = |value: &str| {
            let value = value.to_lowercase();
            if value.chars().count() >= 2 && seen.insert(value.clone()) {
                result.push(value);
            }
        };
        add(word);
        for segment in word.split('_') {
            add(segment);
            let chars = segment.char_indices().collect::<Vec<_>>();
            let mut start = 0;
            for i in 1..chars.len() {
                let prev = chars[i - 1].1;
                let current = chars[i].1;
                let next_lower = chars.get(i + 1).is_some_and(|(_, c)| c.is_lowercase());
                if current.is_uppercase()
                    && (prev.is_lowercase() || prev.is_uppercase() && next_lower)
                {
                    add(&segment[start..chars[i].0]);
                    start = chars[i].0;
                }
            }
            if start > 0 {
                add(&segment[start..]);
            }
        }
    }
    result
}

pub fn tsquery(input: &str) -> String {
    // Terms contain only Unicode alphanumerics and underscores. No tsquery operators, quotes,
    // prefix wildcards or user-supplied syntax can enter this expression.
    let expanded = super::rank::expanded_memory_query_text(input);
    tokens(&expanded)
        .into_iter()
        .take(MAX_TERMS)
        .map(|term| format!("'{term}'"))
        .collect::<Vec<_>>()
        .join(" | ")
}

/// Expansions discover candidates, but are not independent evidence that a
/// fallback result answers the request. Require one original content anchor.
pub fn anchored(query: &str, document: &str) -> bool {
    let document = tokens(document).into_iter().collect::<HashSet<_>>();
    tokens(query).into_iter().take(MAX_TERMS).any(|term| {
        ![
            "the",
            "and",
            "for",
            "with",
            "this",
            "that",
            "what",
            "how",
            "does",
            "are",
            "can",
            "our",
            "from",
            "should",
            "please",
            "about",
            "into",
            "when",
            "where",
            "which",
            "have",
            "has",
            "to",
            "of",
            "is",
            "in",
            "on",
            "it",
            "do",
            "we",
            "an",
            "be",
            "check",
            "checks",
            "everything",
            "help",
            "fix",
            "repair",
        ]
        .contains(&term.as_str())
            && document.contains(&term)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unicode_symbols_and_operator_input_are_bounded_data() {
        assert_eq!(
            tokens("בדיקת cacheKey HTTPServer cache_key"),
            [
                "בדיקת",
                "cachekey",
                "cache",
                "key",
                "httpserver",
                "http",
                "server",
                "cache_key"
            ]
        );
        assert_eq!(tsquery("שלום עולם"), "'שלום' | 'עולם'");
        assert_eq!(tsquery("foo' | !bar:*"), "'foo' | 'bar'");
        assert_eq!(tsquery("?!"), "");
        assert_eq!(tsquery(&"uniqueWord ".repeat(400)).split(" | ").count(), 3);
        assert_eq!(
            tsquery(&(0..400).map(|n| format!("word{n} ")).collect::<String>())
                .split(" | ")
                .count(),
            MAX_TERMS
        );
        assert!(!tsquery("check cache").contains("metrix"));
    }
}
