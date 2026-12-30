//! Fill spare project task slots with matches supported by both the
//! reranker and embedding similarity. Preserve ordinary picks first.
use super::{Ranked, MAX_ITEMS};
use std::collections::HashSet;

pub(in crate::memory::retrieval) const RULE: &str = "project-task-agreement/v5";

/// Express rerank scores in the training model's scale. Similarity is
/// independent of the reranker's operating point.
const REFERENCE_POINT: f32 = 0.75;
const MIN_SIGNAL: f32 = 0.375;
const MIN_SUM: f32 = 0.85;
const MAX_GAP: f32 = 0.10;
const EMPTY_MIN_SIGNAL: f32 = 0.35;
const EMPTY_MIN_SUM: f32 = 0.80;
const STRONG_SUM: f32 = 0.95;
const STRONG_GAP: f32 = 0.20;

/// Close matches that meet the usual agreement thresholds take priority.
/// For an empty briefing, try slightly weaker close matches next. Alongside
/// ordinary picks, only strong agreement can justify a wider rerank gap.
fn priority(rerank: f32, similarity: f32, best: f32, empty: bool) -> Option<u8> {
    if !similarity.is_finite() {
        return None;
    }
    let weaker = rerank.min(similarity);
    let sum = rerank + similarity;
    let close = rerank >= best - MAX_GAP;
    if close && weaker >= MIN_SIGNAL && sum >= MIN_SUM {
        return Some(0);
    }
    let spare = if empty {
        close && weaker >= EMPTY_MIN_SIGNAL && sum >= EMPTY_MIN_SUM
    } else {
        rerank >= best - STRONG_GAP && weaker >= MIN_SIGNAL && sum >= STRONG_SUM
    };
    spare.then_some(1)
}

/// Only candidates that reached the calibrated, same-project floor are
/// eligible. With space left, none were rejected by the ordinary item cap.
pub(in crate::memory::retrieval) fn fill(
    kept: &mut Vec<Ranked>,
    rejected: &mut Vec<Ranked>,
    floor_only: &HashSet<String>,
    point: f32,
) {
    if kept.len() >= MAX_ITEMS || !point.is_finite() || point <= 0.0 {
        return;
    }
    let score = |row: &Ranked| {
        row.rerank
            .filter(|_| floor_only.contains(&row.id))
            .map(|s| s * REFERENCE_POINT / point)
            .filter(|s| s.is_finite())
    };
    // Compare against the full local window before filtering on similarity.
    // Otherwise a weak signal on the winner could promote a distant runner-up.
    let Some(best) = kept
        .iter()
        .chain(rejected.iter())
        .filter_map(score)
        .reduce(f32::max)
    else {
        return;
    };
    let mut offers: Vec<_> = rejected
        .iter()
        .filter_map(|row| {
            let rerank = score(row)?;
            let tier = priority(rerank, row.semantic?, best, kept.is_empty())?;
            Some((tier, rerank, row.id.clone()))
        })
        .collect();
    offers.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.total_cmp(&a.1)));
    for (_, _, id) in offers.into_iter().take(MAX_ITEMS - kept.len()) {
        if let Some(index) = rejected.iter().position(|row| row.id == id) {
            kept.push(rejected.remove(index));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, score: f32, similarity: f32) -> Ranked {
        Ranked {
            id: id.into(),
            revision: 1,
            candidate: false,
            lexical: 0.0,
            semantic: Some(similarity),
            rerank: Some(score),
            score,
        }
    }

    fn ids(rows: &[Ranked]) -> Vec<&str> {
        rows.iter().map(|r| r.id.as_str()).collect()
    }

    #[test]
    fn fills_spare_places_in_rerank_order_without_displacing_existing_selections() {
        let mut kept = vec![row("original", 0.41, 0.55)];
        let mut rejected = vec![
            row("third", 0.44, 0.42),
            row("second", 0.46, 0.42),
            row("first", 0.49, 0.41),
            row("foreign", 0.90, 0.80),
        ];
        let local = ["original", "first", "second", "third"]
            .map(String::from)
            .into();
        fill(&mut kept, &mut rejected, &local, 0.75);
        assert_eq!(ids(&kept), ["original", "first", "second"]);
        assert_eq!(ids(&rejected), ["third", "foreign"]);
        fill(&mut kept, &mut rejected, &local, 0.75);
        assert_eq!(ids(&kept), ["original", "first", "second"]);
    }

    #[test]
    fn empty_lookup_prefers_agreement_then_takes_close_neighbours_up_to_the_cap() {
        let mut kept = vec![];
        let mut rejected = vec![
            row("best", 0.45, 0.36),
            row("close", 0.42, 0.39),
            row("third", 0.40, 0.46),
            row("fourth", 0.39, 0.46),
        ];
        let local = rejected.iter().map(|r| r.id.clone()).collect();
        fill(&mut kept, &mut rejected, &local, 0.75);
        assert_eq!(ids(&kept), ["third", "fourth", "best"]);
        assert_eq!(ids(&rejected), ["close"]);
    }

    #[test]
    fn empty_lookup_measures_the_gap_against_every_local_score() {
        // A local winner with weak similarity still sets the gap, so a
        // distant runner-up cannot open a silent briefing.
        let mut kept = vec![];
        let mut rejected = vec![row("winner", 0.60, 0.20), row("distant", 0.48, 0.60)];
        let local = rejected.iter().map(|r| r.id.clone()).collect();
        fill(&mut kept, &mut rejected, &local, 0.75);
        assert!(kept.is_empty());
        assert_eq!(rejected.len(), 2);
        // Rows outside the local floor window neither set the gap nor enter,
        // and a reranked row without embedding similarity never opens it.
        let mut rejected = vec![
            row("foreign", 0.95, 0.90),
            row("lexical", 0.55, 0.0),
            row("close", 0.48, 0.60),
        ];
        rejected[1].semantic = None;
        let local = ["lexical", "close"].map(String::from).into();
        fill(&mut kept, &mut rejected, &local, 0.75);
        assert_eq!(ids(&kept), ["close"]);
        assert_eq!(ids(&rejected), ["foreign", "lexical"]);
    }

    #[test]
    fn spare_thresholds_depend_on_the_original_selection() {
        for (score, similarity, best, empty, expected) in [
            (0.35, 0.46, 0.44, true, Some(1)),
            (0.35, 0.46, 0.44, false, None),
            (0.34, 0.55, 0.44, true, None),
            (0.40, 0.39, 0.44, true, None),
            (0.40, 0.51, 0.52, true, None),
            (0.49, 0.47, 0.68, false, Some(1)),
            (0.49, 0.45, 0.68, false, None),
            (0.49, 0.47, 0.70, false, None),
            (0.49, f32::NAN, 0.51, true, None),
        ] {
            assert_eq!(priority(score, similarity, best, empty), expected);
        }
    }

    #[test]
    fn additions_require_two_finite_signals_and_a_close_match() {
        let mut kept = vec![row("original", 0.56, 0.50)];
        let mut rejected = vec![
            row("low_sum", 0.40, 0.40),
            row("weak_similarity", 0.54, 0.35),
            row("weak_rerank", 0.34, 0.52),
            row("gap", 0.42, 0.48),
            row("close", 0.48, 0.42),
            row("invalid", f32::NAN, 0.50),
            row("missing", 0.54, 0.50),
        ];
        rejected.last_mut().unwrap().semantic = None;
        let local = kept.iter().chain(&rejected).map(|r| r.id.clone()).collect();
        for point in [0.0, f32::NAN, 1.0] {
            fill(&mut kept, &mut rejected, &local, point);
            assert_eq!(ids(&kept), ["original"]);
        }
        fill(&mut kept, &mut rejected, &local, 0.75);
        assert_eq!(ids(&kept), ["original", "close"]);
        assert_eq!(rejected.len(), 6);
    }
}
