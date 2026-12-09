//! Exact retrieval keys. Similar-looking tickets are different facts.
//! Ported from Metrix PR #1923 at e29b63dd121f28d98e2051b8d09222a2e90fc550.
//! The database extractor is checked against these same fixtures.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;

use crate::memory::domain::Record;

static UNIT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b[A-Z][A-Z0-9]+(?:-[A-Z][A-Z0-9]*)*-\d+[A-Z]?\b").unwrap());
static PR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:#|\bPR\s+#?|\b(?:pull request|issue)\s+#?)([0-9]+)\b").unwrap()
});
static PATH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:\./)?[A-Za-z0-9_@.-]+(?:/[A-Za-z0-9_@.-]+)+").unwrap());
static NAMED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\b(project|product|repo|repository|host|hostname)\s+([`"']?)([a-z][a-z0-9_-]*)"#,
    )
    .unwrap()
});
static PRODUCTS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(metrix|example[ -]project|hermes|tricktic)\b").unwrap());
static HOST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(build-server|workstation-wsl|workstation|vps-example|[a-z][a-z0-9-]*\.tail[a-z0-9]+\.ts\.net)\b").unwrap()
});

/// Write-time extraction is deliberately a superset of query scoping. Keep it
/// in parity with the immutable database migration for every ingress.
pub fn extract_memory_identifiers(text: &str) -> Vec<String> {
    extract_identifiers(text, false)
}

/// Query scope must be explicit: generic project prose is a search request,
/// never an identity that can suppress or boost otherwise relevant memory.
pub fn extract_memory_query_identifiers(text: &str) -> Vec<String> {
    extract_identifiers(text, true)
}

fn extract_identifiers(text: &str, query: bool) -> Vec<String> {
    let mut ids = BTreeSet::new();
    for m in UNIT.find_iter(text) {
        let value = m.as_str();
        let kind = if value.starts_with("ADR-") {
            "adr"
        } else {
            "unit"
        };
        ids.insert(format!("{kind}:{value}"));
    }
    for m in PR.captures_iter(text) {
        let number = m[1].trim_start_matches('0');
        ids.insert(format!(
            "pr:{}",
            if number.is_empty() { "0" } else { number }
        ));
    }
    for m in PATH.find_iter(text) {
        let value = m.as_str().trim_start_matches("./").trim_end_matches('.');
        // URLs/repository names are not repo file paths. Require a file suffix
        // or a repository-owned root; never lowercase case-sensitive paths.
        let root = value.split('/').next().unwrap_or_default();
        if matches!(
            root,
            "apps"
                | "crates"
                | "packages"
                | "docs"
                | "scripts"
                | "migrations"
                | "src"
                | "tests"
                | "infra"
                | "orchestration"
        ) || value
            .rsplit('/')
            .next()
            .is_some_and(|s| s.contains('.') && !s.ends_with(".git"))
        {
            ids.insert(format!("path:{value}"));
        }
    }
    for m in NAMED.captures_iter(text) {
        let kind = if m[1].eq_ignore_ascii_case("host") || m[1].eq_ignore_ascii_case("hostname") {
            "host"
        } else {
            "project"
        };
        let name = m[3].to_ascii_lowercase();
        let literal = kind == "host"
            || !m[2].is_empty()
            || m[3].starts_with(|c: char| c.is_ascii_uppercase())
            || name.contains(['-', '_']);
        let reserved_word = [
            "is", "the", "a", "an", "names", "name", "path", "root", "scope", "memory",
        ]
        .contains(&name.as_str());
        let query_prose = [
            "status",
            "settings",
            "configuration",
            "config",
            "runbook",
            "metadata",
            "policy",
            "requirements",
            "planning",
            "overview",
        ]
        .contains(&name.as_str());
        if !reserved_word && (!query || literal && !query_prose) {
            ids.insert(format!("{kind}:{name}"));
        }
    }
    for m in PRODUCTS.find_iter(text) {
        ids.insert(format!(
            "project:{}",
            m.as_str().to_ascii_lowercase().replace(' ', "-")
        ));
    }
    for m in HOST.find_iter(text) {
        let name = m.as_str().to_ascii_lowercase();
        ids.insert(format!("host:{}", name.split('.').next().unwrap_or(&name)));
    }
    ids.into_iter().collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MemoryIdentifierMatch {
    Conflict,
    Neutral,
    Exact,
}

impl MemoryIdentifierMatch {
    pub fn label(self) -> &'static str {
        match self {
            Self::Conflict => "conflict",
            Self::Neutral => "none",
            Self::Exact => "exact",
        }
    }
}

/// Use the most specific requested family. A shared project name must never
/// rescue a wrong ticket/PR/file. Multiple explicitly requested IDs are a union.
pub fn memory_identifier_match(query: &[String], item: &[String]) -> MemoryIdentifierMatch {
    for kind in ["unit:", "pr:", "adr:", "path:", "host:", "project:"] {
        let requested = query
            .iter()
            .filter(|id| id.starts_with(kind))
            .collect::<Vec<_>>();
        if requested.is_empty() {
            continue;
        }
        if requested.iter().any(|id| item.contains(id)) {
            return MemoryIdentifierMatch::Exact;
        }
        return if item.iter().any(|id| id.starts_with(kind)) {
            MemoryIdentifierMatch::Conflict
        } else {
            MemoryIdentifierMatch::Neutral
        };
    }
    MemoryIdentifierMatch::Neutral
}

pub fn match_record(query: &str, item: &Record) -> MemoryIdentifierMatch {
    memory_identifier_match(
        &extract_memory_query_identifiers(query),
        &extract_memory_identifiers(&format!(
            "{}\n{}\n{}",
            item.title, item.summary, item.content
        )),
    )
}

/// EX-170: a task start does not ask for an identity. Its text names the
/// card being started, and the hook adds the repository, so as a filter it
/// removed every memory that mentions another card and filled the candidate
/// list with every memory that mentions the product. Measured on the
/// 16 November 2026 benchmark copy: 9 of 13 automatic-delivery cases had a
/// needed memory removed this way or crowded out of the candidates.
pub fn scope_identifiers(q: &memory_protocol::memory::retrieval::Recall) -> Vec<String> {
    if q.automatic {
        Vec::new()
    } else {
        extract_memory_query_identifiers(&q.query)
    }
}

/// How a memory relates to the lookup. At a task start a memory about the
/// same card, pull request, decision record or file comes first; nothing is a
/// conflict, and a shared product or host name means nothing.
pub fn match_for(
    q: &memory_protocol::memory::retrieval::Recall,
    item: &Record,
) -> MemoryIdentifierMatch {
    if !q.automatic {
        return match_record(&q.query, item);
    }
    let specific = |id: &String| {
        ["unit:", "pr:", "adr:", "path:"]
            .iter()
            .any(|kind| id.starts_with(kind))
    };
    let requested = extract_memory_query_identifiers(&q.query)
        .into_iter()
        .filter(specific)
        .collect::<Vec<_>>();
    if requested.is_empty() {
        return MemoryIdentifierMatch::Neutral;
    }
    let named = extract_memory_identifiers(&format!(
        "{}\n{}\n{}",
        item.title, item.summary, item.content
    ));
    if requested.iter().any(|id| named.contains(id)) {
        MemoryIdentifierMatch::Exact
    } else {
        MemoryIdentifierMatch::Neutral
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_task_start_neither_excludes_other_cards_nor_boosts_the_product_name() {
        use memory_protocol::memory::retrieval::Recall;
        let text = "Work on board card EX-170: task starts\nRepository: tricktic-memory";
        let asked = Recall {
            query: text.into(),
            ..Default::default()
        };
        let task_start = Recall {
            automatic: true,
            ..asked.clone()
        };
        let memory = |content: &str| {
            let mut r = crate::memory::domain::tests::record();
            r.title = "Lesson".into();
            r.summary = String::new();
            r.content = content.into();
            r
        };
        let other_card = memory("EX-161 set the delivery floor in TrickTic Memory.");
        let same_card = memory("EX-170 measured the reranker budget.");
        let product_only = memory("TrickTic Memory keeps one writer.");
        // Asked recall keeps exact scoping: another card is a different fact.
        assert_eq!(
            scope_identifiers(&asked),
            ["project:tricktic", "unit:EX-170"]
        );
        assert_eq!(
            match_for(&asked, &other_card),
            MemoryIdentifierMatch::Conflict
        );
        assert_eq!(match_for(&asked, &same_card), MemoryIdentifierMatch::Exact);
        // A task start filters nothing in the database and never conflicts.
        assert!(scope_identifiers(&task_start).is_empty());
        assert_eq!(
            match_for(&task_start, &other_card),
            MemoryIdentifierMatch::Neutral
        );
        assert_eq!(
            match_for(&task_start, &same_card),
            MemoryIdentifierMatch::Exact
        );
        assert_eq!(
            match_for(&task_start, &product_only),
            MemoryIdentifierMatch::Neutral
        );
        // Without a card, pull request, decision record or file, nothing is exact.
        let plain = Recall {
            query: "Redesign the settings page\nRepository: tricktic-memory".into(),
            automatic: true,
            ..Default::default()
        };
        assert_eq!(
            match_for(&plain, &product_only),
            MemoryIdentifierMatch::Neutral
        );
    }

    #[test]
    fn judge_note_identifiers_are_whole_and_canonical() {
        let ids = extract_memory_identifiers("EX-ALPHA-17 vs EX-BETA-18; EXUSE-40-IDENTIFIER-SCOPED-RETRIEVAL; PR 0086 / #86; ADR-129; crates/db/src/memory.rs:40; project Metrix; Example Project; host build-server");
        for expected in [
            "unit:EX-ALPHA-17",
            "unit:EX-BETA-18",
            "unit:EXUSE-40",
            "pr:86",
            "adr:ADR-129",
            "path:crates/db/src/memory.rs",
            "project:metrix",
            "project:example-project",
            "host:build-server",
        ] {
            assert!(
                ids.iter().any(|id| id == expected),
                "missing {expected}: {ids:?}"
            );
        }
        assert_eq!(ids.iter().filter(|id| *id == "pr:86").count(), 1);
        assert!(!ids.iter().any(|id| id == "unit:ADR-129"));
    }

    #[test]
    fn generic_project_prose_is_not_an_identifier() {
        assert!(extract_memory_query_identifiers(
            "project status product planning host runbook repo configuration"
        )
        .is_empty());
        assert_eq!(
            extract_memory_query_identifiers("project `quasar`"),
            ["project:quasar"]
        );
        assert_eq!(
            extract_memory_query_identifiers("project Quasar"),
            ["project:quasar"]
        );
        assert_eq!(
            extract_memory_query_identifiers("product quasar-app"),
            ["project:quasar-app"]
        );
    }

    #[test]
    fn shared_project_does_not_rescue_conflicting_ticket() {
        let query = extract_memory_identifiers("Metrix EX-ALPHA-17");
        assert_eq!(
            memory_identifier_match(&query, &extract_memory_identifiers("Metrix EX-BETA-18")),
            MemoryIdentifierMatch::Conflict
        );
        assert_eq!(
            memory_identifier_match(
                &query,
                &extract_memory_identifiers("Metrix EX-ALPHA-17 supersedes EX-BETA-18")
            ),
            MemoryIdentifierMatch::Exact
        );
        assert_eq!(
            memory_identifier_match(&query, &extract_memory_identifiers("Metrix voice lessons")),
            MemoryIdentifierMatch::Neutral
        );
    }

    #[test]
    fn paths_prs_adrs_hosts_and_projects_conflict_only_when_requested() {
        for (query, wrong, exact) in [
            ("PR 86", "PR #87", "#86"),
            ("ADR-129", "ADR-128", "ADR-129"),
            (
                "apps/api/src/memory.rs",
                "crates/db/src/memory.rs",
                "apps/api/src/memory.rs:42",
            ),
            (
                "host build-server",
                "host workstation",
                "build-server.tailexample.ts.net",
            ),
            ("project Metrix", "project Tricktic", "Metrix"),
        ] {
            assert_eq!(
                memory_identifier_match(
                    &extract_memory_query_identifiers(query),
                    &extract_memory_identifiers(wrong)
                ),
                MemoryIdentifierMatch::Conflict
            );
            assert_eq!(
                memory_identifier_match(
                    &extract_memory_query_identifiers(query),
                    &extract_memory_identifiers(exact)
                ),
                MemoryIdentifierMatch::Exact
            );
        }
        assert_eq!(
            memory_identifier_match(
                &extract_memory_identifiers("unrelated prompt"),
                &extract_memory_identifiers("PR #86")
            ),
            MemoryIdentifierMatch::Neutral
        );
    }
}
