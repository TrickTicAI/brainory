//! Metrix EXUSE-39 note_metadata_v1; output contains class counts only.
use serde::Deserialize;
use std::collections::BTreeSet;
#[derive(Deserialize)]
pub(super) struct Label {
    pub item_id: String,
    pub verdict: String,
    pub note: String,
    pub title: String,
    pub scope_type: String,
    pub scope_id: String,
    pub status: String,
    pub is_latest: bool,
}

pub(super) const CLASSES: [&str; 5] = [
    "identifier_mismatch",
    "wrong_project",
    "stale_superseded",
    "generic_boilerplate",
    "other",
];
fn identifiers(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .filter(|s| {
            s.contains('-')
                && s.chars().any(|c| c.is_ascii_alphabetic())
                && s.rsplit('-')
                    .next()
                    .is_some_and(|v| !v.is_empty() && v.chars().all(|c| c.is_ascii_digit()))
        })
        .map(str::to_ascii_lowercase)
        .collect()
}

// Stable precedence, versioned as note_metadata_v1. Metadata catches lifecycle
// and project failures even when the judge uses a different phrasing.
pub(super) fn failure_class(
    query: &str,
    scope_type: &str,
    scope_id: &str,
    label: &Label,
) -> &'static str {
    let note = label.note.to_ascii_lowercase();
    let mentions = |words: &[&str]| words.iter().any(|word| note.contains(word));
    let query_ids = identifiers(query);
    let item_ids = identifiers(&label.title);
    if mentions(&[
        "identifier mismatch",
        "wrong identifier",
        "different ticket",
        "wrong ticket",
        "different card",
        "issue id mismatch",
    ]) || (!query_ids.is_empty() && !item_ids.is_empty() && query_ids.is_disjoint(&item_ids))
    {
        "identifier_mismatch"
    } else if mentions(&[
        "wrong project",
        "different project",
        "unrelated project",
        "cross-project",
        "cross scope",
        "cross-scope",
    ]) || (label.scope_type == "project"
        && scope_type == "project"
        && label.scope_id != scope_id)
    {
        "wrong_project"
    } else if label.status != "active"
        || !label.is_latest
        || mentions(&[
            "stale",
            "superseded",
            "outdated",
            "obsolete",
            "no longer",
            "expired",
        ])
    {
        "stale_superseded"
    } else if mentions(&[
        "boilerplate",
        "generic",
        "too broad",
        "non-specific",
        "general advice",
        "common knowledge",
    ]) || label
        .title
        .to_ascii_lowercase()
        .contains("general guidelines")
    {
        "generic_boilerplate"
    } else {
        "other"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn independent_metadata_and_precedence_classify_failures() {
        let mut l = Label {
            item_id: "fixture".into(),
            verdict: "negative".into(),
            note: String::new(),
            title: "EXR-12 local validation".into(),
            scope_type: "project".into(),
            scope_id: "other".into(),
            status: "archived".into(),
            is_latest: false,
        };
        assert_eq!(
            failure_class("EXR-13 validation", "project", "here", &l),
            "identifier_mismatch"
        );
        assert_eq!(
            failure_class("validation", "project", "here", &l),
            "wrong_project"
        );
        l.scope_id = "here".into();
        assert_eq!(
            failure_class("validation", "project", "here", &l),
            "stale_superseded"
        );
        l.status = "active".into();
        l.is_latest = true;
        l.note = "generic boilerplate".into();
        assert_eq!(
            failure_class("validation", "project", "here", &l),
            "generic_boilerplate"
        );
        l.note.clear();
        assert_eq!(failure_class("validation", "project", "here", &l), "other");
    }
}
