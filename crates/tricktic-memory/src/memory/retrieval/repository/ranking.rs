//! Break ties between passages that inherit the same file or heading rank.
//! A passage covering independent parts of a question is stronger evidence
//! than one repeating a common word from its heading.
use std::collections::HashSet;

pub(super) fn coverage(terms: &[String], location: &str, body: &str) -> f64 {
    if terms.is_empty() {
        return 1.0;
    }
    let words = |text: &str| {
        super::super::query::tokens(text)
            .into_iter()
            .collect::<HashSet<_>>()
    };
    let location = words(location);
    let body = words(body);
    let mut coverage = 0.0;
    for term in terms {
        if body.contains(term) {
            coverage += 1.0;
        } else if location.contains(term) {
            coverage += 0.65;
        }
    }
    1.0 + coverage / terms.len() as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answering_several_question_terms_beats_repeating_the_title() {
        let terms = ["archive", "checksum", "restore"].map(str::to_owned);
        assert!(
            coverage(
                &terms,
                "archive restore",
                "verify the checksum to restore the archive"
            ) > coverage(&terms, "archive restore", "archive archive archive")
        );
        assert_eq!(coverage(&[], "", ""), 1.0);
    }
}
