//! Metrix PR #1921, 2bf2b0ca6339cce2f498e83c0b4483bac065df91.
use sha2::{Digest, Sha256};
pub fn normalize_memory_effectiveness_topic(value: &str) -> String {
    let tokens = value
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(str::to_ascii_lowercase)
        .filter(|token| {
            !matches!(
                token.as_str(),
                "a" | "an"
                    | "and"
                    | "are"
                    | "as"
                    | "at"
                    | "be"
                    | "by"
                    | "for"
                    | "from"
                    | "in"
                    | "is"
                    | "it"
                    | "of"
                    | "on"
                    | "or"
                    | "that"
                    | "the"
                    | "this"
                    | "to"
                    | "was"
                    | "were"
                    | "with"
            )
        })
        .take(24)
        .collect::<Vec<_>>();
    if tokens.is_empty() {
        "unknown".to_string()
    } else {
        tokens.join(" ")
    }
}

pub fn memory_query_cluster(query: &str) -> Option<String> {
    if crate::memory::domain::raw_secret_signal(query).is_some()
        || query.to_ascii_lowercase().contains("[redacted")
    {
        return None;
    }
    let topic = normalize_memory_effectiveness_topic(query);
    (topic != "unknown").then(|| format!("{:x}", Sha256::digest(topic.as_bytes())))
}

pub const DEFAULT_MEMORY_CLUSTER_COOLING_HOURS: i64 = 168;
pub const DEFAULT_MEMORY_HOOK_SCORE_MARGIN: f32 = 0.05;

/// Pure margin policy, shared by automatic recall and judged live replay.
/// Call only after applying the scope threshold and clustered-miss gate.
pub fn memory_hook_margin_allows(top: f32, score: f32, margin: f32) -> bool {
    top.is_finite()
        && score.is_finite()
        && margin.is_finite()
        && top - score <= margin.clamp(0.0, 1.0) + f32::EPSILON
}

pub const MEMORY_USEFULNESS_WEIGHT: f64 = 0.35;
pub const MEMORY_USEFULNESS_MIN_MULTIPLIER: f64 = 0.65;
pub const MEMORY_USEFULNESS_MAX_MULTIPLIER: f64 = 1.35;
/// Apply authoritative feedback after reranking, so text overlap cannot erase
/// a judged miss. Callers supply scores only for judged/explicit items.
pub fn memory_judged_relevance_score(score: f32, usefulness: f64) -> f32 {
    if !score.is_finite() || !usefulness.is_finite() {
        return 0.0;
    }
    let multiplier = (1.0 + usefulness.clamp(-1.0, 1.0) * MEMORY_USEFULNESS_WEIGHT).clamp(
        MEMORY_USEFULNESS_MIN_MULTIPLIER,
        MEMORY_USEFULNESS_MAX_MULTIPLIER,
    );
    (score * multiplier as f32).clamp(0.0, 1.0)
}

/// Unknown is abstention, never a negative label.
pub fn valid_signal(signal: &str, score: f64) -> bool {
    score.is_finite()
        && (-1.0..=1.0).contains(&score)
        && match signal {
            "positive" => score >= 0.0,
            "negative" => score <= 0.0,
            "mixed" => (-0.5..=0.5).contains(&score),
            "unknown" => score == 0.0,
            _ => false,
        }
}

/// EXUSE-42 compares implicit-v2 with independent judged labels on the same
/// receipt/item. Thin or one-class samples remain uncalibrated; no default changes.
pub fn calibrate(pairs: &[(f64, f64)]) -> serde_json::Value {
    let pairs: Vec<_> = pairs
        .iter()
        .copied()
        .filter(|(a, b)| a.is_finite() && b.is_finite())
        .collect();
    let positive = pairs.iter().filter(|(_, b)| *b > 0.0).count();
    let negative = pairs.iter().filter(|(_, b)| *b < 0.0).count();
    let ready = pairs.len() >= 100 && positive >= 20 && negative >= 20;
    let mut best = (0.0f64, 1.0f64, 0usize, 0usize, 0usize);
    for threshold in [0.25, 0.30, 0.35, 0.40, 0.50] {
        let tp = pairs
            .iter()
            .filter(|(a, b)| *a >= threshold && *b > 0.0)
            .count();
        let fp = pairs
            .iter()
            .filter(|(a, b)| *a >= threshold && *b <= 0.0)
            .count();
        let fn_ = positive - tp;
        let f1 = if 2 * tp + fp + fn_ > 0 {
            (2 * tp) as f64 / (2 * tp + fp + fn_) as f64
        } else {
            0.0
        };
        let precision = if tp + fp > 0 {
            tp as f64 / (tp + fp) as f64
        } else {
            0.0
        };
        if precision >= 0.8 && (f1 > best.0 || (f1 == best.0 && threshold > best.1)) {
            best = (f1, threshold, tp, fp, fn_);
        }
    }
    serde_json::json!({"version":"memory.implicit-calibration/v1","source":"implicit.v2","reference":"judged.v1",
        "samples":pairs.len(),"positive":positive,"negative":negative,
        "status":if !ready {"insufficient_contrast"} else if best.0==0.0 {"no_safe_threshold"} else {"calibrated"},
        "threshold":if ready && best.0>0.0 {Some(best.1)} else {None},
        "f1":best.0,"true_positive":best.2,"false_positive":best.3,"false_negative":best.4,
        "automatic_activation":false})
}
