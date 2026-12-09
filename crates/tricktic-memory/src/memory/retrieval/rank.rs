//! Extracted deterministic policy from Metrix 2f02e08c rerank.rs.
use std::{cmp::Ordering, collections::HashSet};
// The semantic noise floor below preserves that guard. The relevance threshold
// can now sit lower because weak semantic-only rows do not pass unless a
// non-semantic retrieval leg or reranker also supports them. The EXQ-03 sweep
// over 0.40/0.45/0.48/0.50/0.52/0.55 stays green at 0.48 with no off-domain
// false injections, while rescuing query-expansion/rerank hits that used to be
// false abstentions.
// Tune per-request via relevance_threshold or live via /memory/recall-preview.
pub const DEFAULT_MEMORY_RELEVANCE_THRESHOLD: f32 = 0.48;
pub const ADAPTIVE_MEMORY_RELEVANCE_MIN_THRESHOLD: f32 = 0.42;
pub const ADAPTIVE_MEMORY_RELEVANCE_MAX_THRESHOLD: f32 = 0.56;
pub const ADAPTIVE_MEMORY_SMALL_CORPUS_ITEMS: i64 = 12;
pub const ADAPTIVE_MEMORY_MATURE_CORPUS_ITEMS: i64 = 200;
pub const ADAPTIVE_MEMORY_LOW_RECALL_GROUPS: i64 = 5;
pub const ADAPTIVE_MEMORY_MATURE_RECALL_GROUPS: i64 = 80;
pub const ADAPTIVE_MEMORY_CORPUS_ADJUSTMENT: f32 = 0.04;
// Require two independent examples of each outcome: a single exceptional label
// must not turn a one-sided window into evidence for an F1 operating point.
pub const ADAPTIVE_MEMORY_MIN_LABELS_PER_CLASS: usize = 2;
pub const ADAPTIVE_MEMORY_MIN_JUDGED_INJECTIONS: usize = 2 * ADAPTIVE_MEMORY_MIN_LABELS_PER_CLASS;
pub const ADAPTIVE_MEMORY_THRESHOLD_STEP: f32 = 0.01;
pub const MEMORY_SEMANTIC_NOISE_FLOOR: f32 = 0.52;
/// Recall cutoffs for one embedding space. The constants above were calibrated
/// against Metrix's embedder; cosine scales differ between models, so another
/// space uses its own offline calibration (docs/ops/ex-05-model-activation.md).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpaceCalibration {
    pub noise_floor: f32,
    pub threshold: f32,
    /// Every row lexical recall would return also passes semantic recall.
    pub keep_lexical: bool,
    /// Order selected rows by provider rerank relevance when it was applied.
    pub rerank_order: bool,
}
pub const LEGACY_SPACE_CALIBRATION: SpaceCalibration = SpaceCalibration {
    noise_floor: MEMORY_SEMANTIC_NOISE_FLOOR,
    threshold: DEFAULT_MEMORY_RELEVANCE_THRESHOLD,
    keep_lexical: false,
    rerank_order: false,
};
/// EX-09, 2026-10-08: 337 judged real recalls. Relevant and irrelevant
/// candidates have nearly the same Voyage cosine (medians 0.335 and 0.327), so
/// the floor only drops noise and rerank-3 relevance (medians 0.396 and 0.342)
/// orders the result: twice the relevant rows of lexical recall at 0.30 vs
/// 0.16 precision, one empty recall instead of 27.
pub const VOYAGE_4_LARGE_SPACE_CALIBRATION: SpaceCalibration = SpaceCalibration {
    noise_floor: 0.2,
    threshold: 0.2,
    keep_lexical: true,
    rerank_order: true,
};
/// A space the release has no cutoffs for, such as the deterministic
/// embedder or a fixture, keeps the original constants.
pub fn space_calibration(model: Option<&str>) -> SpaceCalibration {
    model
        .and_then(super::models::space)
        .unwrap_or(LEGACY_SPACE_CALIBRATION)
}
// Abstention gate for DEGRADED (lexical-only) recall, applied to the
// normalized token-overlap relevance score instead of the semantic threshold
// above. When the embedder is down there is no semantic similarity to gate on;
// gating lexical rows against the semantic threshold rejects every row and
// recall returns nothing exactly when the outage fallback is supposed to keep
// it alive. Degraded mode is an outage state that favors recall over
// precision (results are labelled degraded), so this bar is deliberately low:
// it exists to drop zero-overlap rows (e.g. scoped fallback filler), not to
// approximate semantic abstention.
pub const DEGRADED_LEXICAL_RELEVANCE_THRESHOLD: f32 = 0.05;
pub const MEMORY_RRF_K: f32 = 60.0;
pub const MEMORY_LEXICAL_ONLY_RETRIEVAL_WEIGHT: f32 = 0.45;
pub const MEMORY_GRAPH_RETRIEVAL_WEIGHT: f32 = 0.60;
pub const MEMORY_RELEVANCE_SCORE_NORMALIZER: f32 = 12.0;
pub const RECOMMENDED_RERANKER_MODELS: &[&str] = &[
    "bge-reranker-v2-m3",
    "jina-reranker-v2",
    "ms-marco-MiniLM-L6-v2",
];

pub struct MemoryRerankDocument {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub content: String,
    pub original_rank: usize,
}
pub fn normalize_memory_text_relevance_score(score: f32) -> f32 {
    if !score.is_finite() || score <= 0.0 {
        0.0
    } else {
        (score / MEMORY_RELEVANCE_SCORE_NORMALIZER).clamp(0.0, 1.0)
    }
}

pub fn normalize_memory_semantic_similarity_score(score: f32) -> f32 {
    if !score.is_finite() {
        0.0
    } else {
        score.clamp(0.0, 1.0)
    }
}

pub fn normalize_memory_rrf_leg_score(score: f32) -> f32 {
    if !score.is_finite() || score <= 0.0 {
        0.0
    } else {
        (score / (1.0 / (MEMORY_RRF_K + 1.0))).clamp(0.0, 1.0)
    }
}

pub fn memory_retrieval_relevance_score(
    _semantic_rrf_score: Option<f32>,
    lexical_rrf_score: Option<f32>,
    graph_rrf_score: Option<f32>,
) -> Option<f32> {
    // Semantic RRF rank is intentionally excluded from the abstention rescue:
    // semantic similarity itself is the calibrated semantic signal. Non-semantic
    // legs can rescue phrase mismatch because they prove an independent lexical
    // or graph hit.
    let lexical_score = lexical_rrf_score
        .map(normalize_memory_rrf_leg_score)
        .map(|score| score * MEMORY_LEXICAL_ONLY_RETRIEVAL_WEIGHT);
    let graph_score = graph_rrf_score
        .map(normalize_memory_rrf_leg_score)
        .map(|score| score * MEMORY_GRAPH_RETRIEVAL_WEIGHT);

    [lexical_score, graph_score]
        .into_iter()
        .flatten()
        .max_by(|left, right| left.partial_cmp(right).unwrap_or(Ordering::Equal))
        .map(|score| score.clamp(0.0, 1.0))
}

pub fn memory_abstention_score(
    semantic_similarity_score: Option<f32>,
    retrieval_score: Option<f32>,
    rerank_score: Option<f32>,
    rerank_applied: bool,
) -> Option<f32> {
    memory_abstention_score_with(
        MEMORY_SEMANTIC_NOISE_FLOOR,
        semantic_similarity_score,
        retrieval_score,
        rerank_score,
        rerank_applied,
    )
}

pub fn memory_abstention_score_with(
    noise_floor: f32,
    semantic_similarity_score: Option<f32>,
    retrieval_score: Option<f32>,
    rerank_score: Option<f32>,
    rerank_applied: bool,
) -> Option<f32> {
    let semantic_score = semantic_similarity_score
        .map(normalize_memory_semantic_similarity_score)
        .filter(|score| *score >= noise_floor);
    let retrieval_score = retrieval_score
        .filter(|score| score.is_finite())
        .map(|score| score.clamp(0.0, 1.0));
    let rerank_score = if rerank_applied {
        rerank_score.map(normalize_memory_text_relevance_score)
    } else {
        None
    };

    [semantic_score, retrieval_score, rerank_score]
        .into_iter()
        .flatten()
        .max_by(|left, right| left.partial_cmp(right).unwrap_or(Ordering::Equal))
}

pub fn memory_text_relevance_score(query: &str, title: &str, summary: &str, content: &str) -> f32 {
    let expanded_query = expanded_memory_query_text(query);
    let query_tokens = super::query::tokens(&expanded_query)
        .into_iter()
        .take(super::query::MAX_TERMS)
        .collect::<Vec<_>>();
    let document = MemoryRerankDocument {
        id: String::new(),
        title: title.to_string(),
        summary: summary.to_string(),
        content: content.to_string(),
        original_rank: 1,
    };
    local_text_score(&query_tokens, query, &document)
}

pub fn expand_memory_query(query: &str) -> Vec<String> {
    let original = normalize_query_text(query);
    if original.is_empty() {
        return Vec::new();
    }

    let tokens = ordered_query_tokens(&original);
    let mut variants = vec![original.clone()];
    let keywords = tokens
        .iter()
        .filter(|token| !QUERY_EXPANSION_STOP_WORDS.contains(&token.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    let expansion_terms = query_expansion_terms(&tokens);

    if !keywords.is_empty() && keywords.join(" ") != original {
        variants.push(keywords.join(" "));
    }
    if !expansion_terms.is_empty() {
        variants.push(expansion_terms.join(" "));
        let mut pseudo_doc = keywords;
        for term in expansion_terms {
            if !pseudo_doc.iter().any(|existing| existing == &term) {
                pseudo_doc.push(term);
            }
        }
        if !pseudo_doc.is_empty() {
            variants.push(pseudo_doc.join(" "));
        }
    }

    dedupe_query_variants(variants, DEFAULT_MEMORY_QUERY_EXPANSION_VARIANTS)
}

pub fn expanded_memory_query_text(query: &str) -> String {
    expand_memory_query(query).join(" ")
}

fn local_text_score(
    query_tokens: &[String],
    original_query: &str,
    candidate: &MemoryRerankDocument,
) -> f32 {
    if query_tokens.is_empty() {
        return 0.0;
    }
    let title_tokens = tokenize(&candidate.title);
    let summary_tokens = tokenize(&candidate.summary);
    let content_tokens = tokenize(&candidate.content);
    let title_overlap = weighted_overlap(query_tokens, &title_tokens, 5.0);
    let summary_overlap = weighted_overlap(query_tokens, &summary_tokens, 3.0);
    let content_overlap = weighted_overlap(query_tokens, &content_tokens, 1.0);
    let phrase_bonus = exact_phrase_bonus(original_query, candidate);
    title_overlap + summary_overlap + content_overlap + phrase_bonus
}

fn weighted_overlap(query_tokens: &[String], candidate_tokens: &[String], weight: f32) -> f32 {
    let candidate = candidate_tokens
        .iter()
        .map(String::as_str)
        .collect::<HashSet<_>>();
    query_tokens
        .iter()
        .filter(|token| candidate.contains(token.as_str()))
        .count() as f32
        * weight
}

fn exact_phrase_bonus(query: &str, candidate: &MemoryRerankDocument) -> f32 {
    // Component tokens are useful for overlap, but not for exact phrases:
    // splitting cache_key or deduplicating repeated words changes the phrase.
    let words = query.split_whitespace().collect::<Vec<_>>();
    if words.len() < 2 || words.len() > super::query::MAX_TERMS {
        return 0.0;
    }
    let phrase = words.join(" ").to_lowercase();
    let haystack = format!(
        "{} {} {}",
        candidate.title.to_lowercase(),
        candidate.summary.to_lowercase(),
        candidate.content.to_lowercase()
    );
    if haystack.contains(&phrase) {
        words.len() as f32
    } else {
        0.0
    }
}

fn tokenize(input: &str) -> Vec<String> {
    let mut tokens = super::query::tokens(input);
    tokens.sort();
    tokens
}

fn normalize_query_text(query: &str) -> String {
    query.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn ordered_query_tokens(input: &str) -> Vec<String> {
    super::query::tokens(input)
        .into_iter()
        .take(super::query::MAX_TERMS)
        .collect()
}

fn query_expansion_terms(tokens: &[String]) -> Vec<String> {
    let mut terms = Vec::new();
    for token in tokens {
        for (source, expansions) in QUERY_EXPANSION_SYNONYMS {
            if token == source {
                for expansion in *expansions {
                    let expansion = expansion.to_string();
                    if !terms.iter().any(|existing| existing == &expansion) {
                        terms.push(expansion);
                    }
                }
            }
        }
    }
    terms.truncate(super::query::MAX_EXPANSIONS);
    terms
}

fn dedupe_query_variants(variants: Vec<String>, limit: usize) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut deduped = Vec::new();
    for variant in variants {
        let mut bounded = String::new();
        let mut characters = 0;
        for word in variant.split_whitespace() {
            let additional = word.chars().count() + usize::from(!bounded.is_empty());
            if characters + additional > 4_000 {
                break;
            }
            if !bounded.is_empty() {
                bounded.push(' ');
            }
            bounded.push_str(word);
            characters += additional;
        }
        if bounded.is_empty() {
            continue;
        }
        let key = bounded.to_lowercase();
        if seen.insert(key) {
            // A character cutoff inside an identifier invents a new term.
            deduped.push(bounded);
        }
        if deduped.len() >= limit.max(1) {
            break;
        }
    }
    deduped
}

const QUERY_EXPANSION_STOP_WORDS: &[&str] = &[
    "about", "after", "also", "before", "does", "from", "have", "into", "near", "that", "the",
    "then", "there", "this", "what", "when", "where", "which", "while", "with", "would",
];

const QUERY_EXPANSION_SYNONYMS: &[(&str, &[&str])] = &[
    ("check", &["validate", "validation", "gate"]),
    ("checks", &["validate", "validation", "gate"]),
    ("everything", &["validate", "validation", "gate"]),
    ("push", &["branch", "pre-push", "validate"]),
    ("command", &["cli", "script", "run"]),
    ("commands", &["cli", "executor", "execution"]),
    ("locally", &["daemon", "host", "execution"]),
    ("executes", &["daemon", "execution"]),
    ("decides", &["hub", "control", "plane"]),
    ("external", &["connector", "contracts"]),
    ("tools", &["connector", "contracts"]),
    ("domain", &["owned", "contract"]),
    ("facts", &["memory", "postgresql", "durable"]),
    ("stored", &["postgresql", "database", "durable"]),
    ("long", &["durable", "persistent"]),
    ("term", &["durable", "persistent"]),
    ("dangerous", &["guardrails", "safety", "blocked"]),
    ("automatic", &["auto-mode", "guardrails"]),
    ("system", &["security", "guardrails"]),
    ("changes", &["actions", "guardrails"]),
    ("frontend", &["ui", "components", "primitives"]),
    ("primitives", &["ui", "components"]),
    ("package", &["packages", "library"]),
    ("typescript", &["api", "client", "contracts"]),
    ("client", &["generated", "api", "contracts"]),
    ("generated", &["contracts", "schema"]),
    ("coordination", &["orchestration", "board"]),
    ("parallel", &["agents", "orchestration", "board"]),
    ("agents", &["orchestration", "board"]),
    ("source", &["canonical", "truth"]),
    ("truth", &["canonical", "board"]),
];

const DEFAULT_MEMORY_QUERY_EXPANSION_VARIANTS: usize = 4;

/// Metrix SQL's bounded usefulness and strength-adjusted temporal multiplier.
/// Only the retained aggregate is consumed; retired label metadata is inert.
pub fn policy_multiplier(record: &crate::memory::domain::Record, at: time::OffsetDateTime) -> f32 {
    let usefulness = record
        .extensions
        .get("usefulness_score")
        .and_then(serde_json::Value::as_f64)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
        .clamp(-1.0, 1.0);
    let strength = record
        .extensions
        .get("strength")
        .and_then(serde_json::Value::as_f64)
        .filter(|v| v.is_finite())
        .unwrap_or(1.0)
        .max(1.0);
    let last = record
        .extensions
        .get("last_used_at")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(&record.recorded_from);
    let hours = crate::memory::domain::timestamp(last)
        .map(|t| (at - t).as_seconds_f64().max(0.0) / 3600.0)
        .unwrap_or(0.0);
    temporal_multiplier(&record.kind, hours, strength, usefulness) * confidence_weight(record)
}

/// EX-14: a memory that went live on a midband judge vote ranks below
/// trusted memories, under fusion and provider rerank ordering alike.
pub fn confidence_weight(record: &crate::memory::domain::Record) -> f32 {
    if crate::memory::candidates::settle::midband(record) {
        crate::memory::candidates::settle::MIDBAND_WEIGHT
    } else {
        1.0
    }
}

/// Shared by retrieval and the read-only source adapter, using admitted signals.
pub fn temporal_multiplier(kind: &str, hours: f64, strength: f64, usefulness: f64) -> f32 {
    let decay = (-hours.max(0.0) / (168.0 * strength.max(1.0))).exp();
    let decay = if kind == "episodic" {
        decay
    } else {
        decay.max(0.5)
    };
    ((1.0 + usefulness * 0.35).clamp(0.65, 1.35) * decay) as f32
}
