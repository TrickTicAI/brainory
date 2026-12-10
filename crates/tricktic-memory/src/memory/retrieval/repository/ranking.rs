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
