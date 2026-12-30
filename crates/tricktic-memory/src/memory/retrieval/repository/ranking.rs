//! Break ties between passages that inherit the same file or heading rank.
//! A passage covering independent parts of a question is stronger evidence
//! than one repeating a common word from its heading.
use std::{collections::HashSet, path::Path, sync::LazyLock};

use regex::Regex;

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

// Dated reports often repeat the same operational vocabulary on every run.
// Preserve their weight when the question asks for a dated or historical result.
static REPORT_DATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[^0-9])(?:19|20)[0-9]{2}[-_]?(?:0[1-9]|1[0-2])[-_]?(?:0[1-9]|[12][0-9]|3[01])(?:[^0-9]|$)").unwrap()
});

pub(super) fn asks_for_history(terms: &[String]) -> bool {
    terms.iter().any(|word| {
        word.parse::<u16>()
            .is_ok_and(|n| (1900..=2099).contains(&n))
            || REPORT_DATE.is_match(word)
            || matches!(
                word.as_str(),
                "historical"
                    | "history"
                    | "incident"
                    | "postmortem"
                    | "receipt"
                    | "previous"
                    | "yesterday"
            )
    })
}

/// A README or operations guide describes current behavior, while a plan may
/// describe a future change. Keep ordinary relevance for explicit source requests.
pub(super) fn prefers_current_guides(terms: &[String]) -> bool {
    const SOURCE_TERMS: &[&str] = &[
        "plan",
        "plans",
        "roadmap",
        "proposal",
        "milestone",
        "test",
        "tests",
        "testing",
        "fixture",
        "fixtures",
        "class",
        "function",
        "symbol",
        "method",
        "struct",
        "implementation",
        "implemented",
    ];
    !terms
        .iter()
        .any(|term| SOURCE_TERMS.contains(&term.as_str()))
}

pub(super) fn document_weight(path: &str, historical: bool, prefer_guides: bool) -> f64 {
    let file = Path::new(path);
    let extension = file
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    if historical
        || !["md", "mdx", "markdown"]
            .iter()
            .any(|ext| extension.eq_ignore_ascii_case(ext))
    {
        return 1.0;
    }
    let stem = file
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    if REPORT_DATE.is_match(stem) {
        return 0.3;
    }
    if prefer_guides {
        let mut dirs = path.rsplit('/').skip(1);
        if dirs.clone().any(|dir| matches!(dir, "plans" | "roadmap")) {
            return 0.5;
        }
        if stem.eq_ignore_ascii_case("README") || dirs.any(|dir| dir == "ops") {
            return 1.5;
        }
    }
    1.0
}

fn matched_command_terms(terms: &HashSet<&str>, location: &HashSet<String>, body: &str) -> usize {
    let mut matched = HashSet::new();
    let mut shell_block = false;
    for line in body.lines().map(str::trim) {
        if let Some(language) = line
            .strip_prefix("```")
            .or_else(|| line.strip_prefix("~~~"))
        {
            shell_block = matches!(
                language.trim(),
                "sh" | "bash" | "shell" | "console" | "zsh" | "powershell" | "ps1" | "cmd"
            );
            continue;
        }
        // An index chunk can begin in the middle of a fenced example. A shell
        // prompt or an invocation with an option still identifies that line.
        let mut words = line.split_whitespace();
        let executable = words.next().unwrap_or_default();
        let argument = words.next().unwrap_or_default();
        let invocation = executable.starts_with("./")
            || executable.starts_with("../")
            || executable.starts_with('/')
            || (executable.starts_with(|ch: char| ch.is_ascii_lowercase())
                && (argument.starts_with('-') || argument.contains('/'))
                && line.contains(" --"));
        if shell_block || line.starts_with("$ ") || invocation {
            matched.extend(
                super::super::query::tokens(line)
                    .into_iter()
                    .filter(|w| terms.contains(w.as_str()) && !location.contains(w)),
            );
        }
    }
    matched.len().min(3)
}

/// A filename or heading can identify the subject while a different part of
/// the question identifies the answering paragraph. Count those remaining
/// words separately so adjacent chunks do not all inherit the same evidence.
pub(super) fn asked_evidence(
    terms: &HashSet<&str>,
    path: &str,
    section: &str,
    body: &str,
    opening: bool,
    file_weight: f64,
) -> f64 {
    if terms.is_empty() {
        return 1.0;
    }
    let tokens = super::super::query::tokens;
    let title_match = |words: &[String]| {
        let hits = words.iter().filter(|w| terms.contains(w.as_str())).count();
        hits as f64 / words.len().max(1) as f64
    };
    let filename = std::path::Path::new(path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let heading = tokens(section);
    let title = title_match(&tokens(filename)) + title_match(&heading);
    let location: HashSet<_> = tokens(path).into_iter().chain(heading).collect();
    let command = matched_command_terms(terms, &location, body) as f64;
    let body: HashSet<_> = tokens(body).into_iter().collect();
    let mut coverage = 0.0;
    let mut remaining = 0;
    let mut answered = 0;
    for &term in terms {
        let in_body = body.contains(term);
        let in_location = location.contains(term);
        if in_body {
            coverage += 1.0;
        } else if in_location {
            coverage += 0.65;
        }
        if !in_location {
            remaining += 1;
            answered += usize::from(in_body);
        }
    }
    let details = answered as f64 / remaining.max(1) as f64;
    // Prefer the opening of a prose section for equally well-supported answers.
    let lead = if opening && section != "Code layout" {
        0.2
    } else {
        0.0
    };
    file_weight
        * (1.0 + coverage / terms.len() as f64)
        * (1.0 + 1.5 * title + details + lead + 0.7 * command)
}

type RankedPassage = (f64, i64, serde_json::Value);

/// A later paragraph can identify the right section while omitting its opening
/// instruction. Keep the section's rank, but show its opening when that passage
/// has at least two thirds of the leading paragraph's independent score.
pub(super) fn prefer_section_openings(
    distinct: &mut [RankedPassage],
    repeated: &mut [RankedPassage],
) {
    for lead in distinct.iter_mut().take(5) {
        if lead.2.get("preceding_line").is_none() || lead.2["section"] == "Code layout" {
            continue;
        }
        let minimum = lead.0 * (2.0 / 3.0);
        let Some(opening) = repeated
            .iter_mut()
            .take_while(|r| r.0 >= minimum)
            .find(|r| {
                r.2.get("preceding_line").is_none()
                    && r.2["repo"] == lead.2["repo"]
                    && r.2["path"] == lead.2["path"]
                    && r.2["section"] == lead.2["section"]
                    && r.2["line"].as_i64() < lead.2["line"].as_i64()
            })
        else {
            continue;
        };
        // The client also ranks by the wire score. Exchange the source rows
        // with their IDs and citations, preserving both sorted score positions.
        std::mem::swap(&mut lead.1, &mut opening.1);
        std::mem::swap(&mut lead.2, &mut opening.2);
        lead.2["score"] = serde_json::json!(lead.0);
        opening.2["score"] = serde_json::json!(opening.0);
    }
}

/// A neighbor is only rendered if there is spare room. Give complementary
/// evidence its own slot when it outranks the fifth heading; otherwise keep
/// the stronger diversity margin for a second hit in the same section.
pub(super) fn consider_second_passage(
    distinct: &mut [RankedPassage],
    repeated: &mut [RankedPassage],
    terms: &HashSet<&str>,
) {
    let Some((last, leading)) = distinct.get_mut(..5).and_then(|five| five.split_last_mut()) else {
        return;
    };
    let cutoff = last.0;
    for candidate in repeated.iter_mut().take_while(|r| r.0 > cutoff) {
        let row = &candidate.2;
        let Some((_, _, primary)) = leading.iter().find(|(_, _, first)| {
            first["repo"] == row["repo"]
                && first["path"] == row["path"]
                && first["section"] == row["section"]
        }) else {
            continue;
        };
        if row["text"] == primary["text"] {
            continue;
        }
        let neighbor = ["preceding", "continuation"]
            .iter()
            .any(|field| primary[*field] == row["text"]);
        let words = |value: &serde_json::Value| {
            super::super::query::tokens(value.as_str().unwrap_or_default())
        };
        let first = words(&primary["text"]);
        let complementary = words(&row["text"])
            .iter()
            .any(|word| terms.contains(word.as_str()) && !first.contains(word));
        if complementary || (!neighbor && candidate.0 > 1.5 * cutoff) {
            std::mem::swap(last, candidate);
            return;
        }
    }
}

/// Keep the two strongest distinct lexical files. Repeated use on similar
/// tasks can supply the remaining slot, within the existing relevance floor.
pub(super) fn apply_file_use(
    rows: &mut [(f64, i64, serde_json::Value)],
    baseline: &HashSet<i64>,
    votes: &super::history::Votes,
) {
    rows.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut files = HashSet::new();
    let anchors: Vec<_> = rows
        .iter()
        .filter(|(_, id, r)| baseline.contains(id) && files.insert(r["path"].as_str()))
        .take(2)
        .map(|(score, id, _)| (*score, *id))
        .collect();
    let ceiling = anchors
        .last()
        .map_or(f64::INFINITY, |a| a.0 * (1.0 - f64::EPSILON));
    let mut remaining: Vec<_> = rows
        .iter_mut()
        .filter(|(_, id, _)| !anchors.iter().any(|a| a.1 == *id))
        .collect();
    let mut highest = 0.0_f64;
    for (score, _, row) in &mut remaining {
        let used = votes
            .get(row["path"].as_str().unwrap_or_default())
            .copied()
            .unwrap_or_default();
        let boost = if used >= 2 {
            1.0 + (used as f64).ln_1p()
        } else {
            1.0
        };
        *score *= boost;
        highest = highest.max(*score);
    }
    let scale = if highest > ceiling {
        ceiling / highest
    } else {
        1.0
    };
    for (score, _, row) in remaining {
        *score *= scale;
        row["score"] = serde_json::json!(score);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_example_must_match_the_requested_action_to_beat_a_description() {
        let terms = HashSet::from(["archive", "verify", "manifest"]);
        let score = |body| asked_evidence(&terms, "archive.md", "Checks", body, false, 1.0);
        let prose = score("Before upload, verify the manifest for the archive.");
        assert!(score("```sh\nartifact verify --manifest archive\n```") > prose);
        assert_eq!(
            score("verify manifest archive"),
            score("verify manifest archive\n```sh\nartifact list --short\n```")
        );
    }

    #[test]
    fn current_procedure_outranks_a_dated_report_unless_history_is_requested() {
        let current = document_weight("restore-2026-10-02.md", false, true);
        assert!(current < document_weight("restore.md", false, true));
        assert!(current < document_weight("restore-2026-10-02.md", true, true));
        for word in ["20261002", "2026", "incident"] {
            assert!(asks_for_history(&[word.into()]));
        }
        assert!(!asks_for_history(&["restore".into()]));
    }

    #[test]
    fn guides_and_plans_differ_only_for_current_general_questions() {
        for path in [
            "README.md",
            "docs/ops/recovery.md",
            "docs/plans/recovery.md",
        ] {
            assert_eq!(document_weight(path, true, true), 1.0);
            assert_eq!(document_weight(path, false, false), 1.0);
        }
        let weight = |path| document_weight(path, false, true);
        assert!(weight("README.md") > weight("docs/recovery.md"));
        assert!(weight("docs/ops/recovery.md") > weight("docs/plans/recovery.md"));
        assert_eq!(weight("src/ops/recovery.rs"), 1.0);
        assert_eq!(
            weight("docs/ops/recovery.MDX"),
            weight("docs/ops/recovery.md")
        );
        assert!(!prefers_current_guides(&["roadmap".into()]));
        assert!(prefers_current_guides(&["recovery".into()]));
    }

    #[test]
    fn two_text_matches_keep_their_slots_and_other_files_need_independent_votes() {
        let mut rows: Vec<_> = ["a", "b", "c", "d", "e"]
            .into_iter()
            .enumerate()
            .map(|(i, path)| (10.0 - i as f64, i as i64, serde_json::json!({"path":path})))
            .collect();
        let votes = super::super::history::Votes::from([("c".into(), 1), ("e".into(), 3)]);
        apply_file_use(&mut rows, &HashSet::from([0, 1, 2, 3]), &votes);
        rows.sort_by(|a, b| b.0.total_cmp(&a.0));
        assert_eq!(
            rows.iter().map(|r| r.1).take(3).collect::<Vec<_>>(),
            [0, 1, 4]
        );
        assert_eq!(rows[3].1, 2);
    }

    #[test]
    fn asked_lookup_uses_filename_heading_and_details_from_the_body() {
        let query = HashSet::from(["backup", "restore", "checksum"]);
        let evidence =
            |file, heading, body| asked_evidence(&query, file, heading, body, false, 1.0);
        let answer = evidence("docs/backup.md", "Restore", "Verify the checksum.");
        assert!(answer > evidence("backup/notes.md", "Restore", "Verify the checksum."));
        assert!(answer > evidence("docs/backup.md", "Notes", "Verify the checksum."));
        assert!(answer > evidence("docs/backup.md", "Restore", "Backup and restore."));
        assert_eq!(
            asked_evidence(&HashSet::new(), "backup.md", "Restore", "", true, 1.0),
            1.0
        );
    }

    #[test]
    fn a_neighbor_with_new_query_evidence_can_earn_a_visible_slot() {
        let hit = |score, id, section, text| {
            (
                score,
                id,
                serde_json::json!({
                    "repo":"one", "path":"guide.md", "section":section, "text":text
                }),
            )
        };
        let mut distinct = vec![
            hit(9.0, 1, "Archive", "inspect the archive"),
            hit(8.0, 2, "B", "b"),
            hit(7.0, 3, "C", "c"),
            hit(6.0, 4, "D", "d"),
            hit(5.0, 5, "E", "e"),
        ];
        distinct[0].2["continuation"] = serde_json::json!("verify its checksum");
        let mut others = vec![hit(5.1, 6, "Archive", "verify its checksum")];
        consider_second_passage(
            &mut distinct,
            &mut others,
            &HashSet::from(["inspect", "checksum"]),
        );
        assert_eq!(distinct[4].1, 6);
    }

    #[test]
    fn only_a_strong_independent_passage_can_displace_the_fifth_heading() {
        let passage = |score, id, section, text| {
            (
                score,
                id,
                serde_json::json!({
                    "repo":"one", "path":"guide.md", "section":section, "text":text,
                    "preceding":"before", "continuation":"after"
                }),
            )
        };
        let mut distinct = vec![
            passage(10.0, 1, "Restore", "primary"),
            passage(8.0, 2, "Install", "install"),
            passage(7.0, 3, "Configure", "configure"),
            passage(6.0, 4, "Publish", "publish"),
            passage(2.0, 5, "Cleanup", "cleanup"),
        ];
        let mut alternatives = vec![
            passage(7.0, 6, "Restore", "after"),
            passage(6.0, 7, "Restore", "before"),
            passage(5.0, 8, "Restore", "primary"),
            passage(4.5, 9, "Restore", "from another repository"),
            passage(4.0, 10, "Restore", "from another file"),
            passage(3.0, 11, "Restore", "tied at the cutoff"),
        ];
        alternatives[3].2["repo"] = serde_json::json!("two");
        alternatives[4].2["path"] = serde_json::json!("different.md");
        consider_second_passage(&mut distinct, &mut alternatives, &HashSet::new());
        assert_eq!(distinct[4].1, 5);
        alternatives[5].0 = 3.5;
        consider_second_passage(&mut distinct, &mut alternatives, &HashSet::new());
        assert_eq!(
            distinct.iter().map(|r| r.1).collect::<Vec<_>>(),
            [1, 2, 3, 4, 11]
        );
    }

    #[test]
    fn a_supported_section_opening_inherits_its_own_sections_slot() {
        let passage = |score: f64, id, file, line| {
            (
                score,
                id,
                serde_json::json!({"repo":"one", "path":file, "section":"Restore",
                "line":line, "score":score, "url":format!("{file}#L{line}")}),
            )
        };
        let mut lead = passage(9.0, 1, "guide.md", 40);
        lead.2["preceding_line"] = serde_json::json!(38);
        let mut sections = [lead];
        let mut alternatives = [
            passage(8.0, 2, "other.md", 1),
            passage(7.0, 3, "guide.md", 50),
            passage(5.9, 4, "guide.md", 30),
        ];
        prefer_section_openings(&mut sections, &mut alternatives);
        assert_eq!(sections[0].1, 1);
        alternatives[2].0 = 6.0;
        prefer_section_openings(&mut sections, &mut alternatives);
        assert_eq!(sections[0].1, 4);
        assert_eq!(sections[0].2["url"], "guide.md#L30");
        assert_eq!(sections[0].2["score"], 9.0);
        assert_eq!(alternatives[2].1, 1);
        assert_eq!(alternatives[2].2["score"], 6.0);
    }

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
