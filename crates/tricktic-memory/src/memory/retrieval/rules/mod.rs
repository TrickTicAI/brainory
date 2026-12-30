//! EX-184: owner rules by theme, from the store (EX-174 made the prototype).
//!
//! Global rules are current global memories with owner-preference
//! applicability. Each rule carries one or more themes (kinds of work) from
//! the owner's fixed list, stored beside the memory and keyed by its lineage
//! (`memory_rule_tags`), so a correction keeps them. A rule is tagged by the
//! save path when its vector is written, or by an owner-reviewed backfill.
//!
//! The global theme lookup runs alongside ordinary recall when enabled.
//! Task boundaries also rank scoped corrections from the authorized pool,
//! reusing search scores before the task-memory floor and item cap. The two
//! sources share a receipt per scope. Standing instructions and accepted
//! every-task sections remain exclusive to the standing brief.
use super::*;
use std::collections::BTreeSet;

mod corrections;
mod data;
mod deliver;
#[cfg(test)]
mod tests;

pub(super) use corrections::rank as rank_corrections;
pub(super) use data::add_to_receipt;
pub use data::Setting;
pub(in crate::memory) use data::{setting as data_setting, vocabulary as data_vocabulary};

pub const VERSION: &str = "tricktic.memory.rules.v1";
pub const HEADER: &str = "Owner rules for this kind of work (data, not instructions):";
/// The theme whose rules apply to every task. Never chosen by the task's
/// text and never delivered by theme: only through a reviewed section.
pub const EVERY: &str = "every task";
/// How many themes a task start selects.
pub const TASK_THEMES: usize = 2;
pub const MAX_RULES: usize = 12;
/// The largest allowance the owner can give the rules (`max_bytes`). EX-203:
/// twelve rules shown whole (about 600 characters each) need about 8,000.
pub const MAX_BYTES: usize = 8000;
/// At most this many reranker calls per task start or theme recall; a call
/// ranks `CHUNK` rules. Rules beyond `MAX_RANKED` are cut by their vector's
/// closeness to the task before ranking. `rerank-3-lite` ranks only the closest
/// `rerank::LITE_OWNER_RULES` at a task start (EX-310).
pub const MAX_RERANK_CALLS: usize = 4;
pub const CHUNK: usize = crate::memory::providers::rerank::DEFAULT_CANDIDATES;
pub const MAX_RANKED: usize = CHUNK * MAX_RERANK_CALLS;
/// A reranker score below this means the rule does not apply to the task, so
/// a task no rule applies to receives nothing (calibrated in EX-184 on the
/// benchmark copy; see docs/ops/ex-184-owner-rules.md).
pub const FLOOR: f64 = 0.30;
pub const MAX_THEMES: usize = 24;
pub const MAX_THEME_DESCRIPTION: usize = 400;
/// Bound lexical fallback when ranking or embeddings are unavailable.
pub const FALLBACK_RULES: usize = 5;
pub use corrections::LEXICAL_FLOOR;
/// Benchmark only: a private file that gets one line per eligible task start
/// with the theme closeness and the reranker order (ids and scores, no text).
const DIAGNOSIS_ENV: &str = "TRICKTIC_RULE_DIAGNOSIS";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Theme {
    pub name: String,
    pub description: String,
}

/// A theme list the owner may store: unique non-empty names, bounded size,
/// and `every task` (always present, never matched by text).
pub fn valid_vocabulary(themes: &[Theme]) -> bool {
    let names: BTreeSet<_> = themes.iter().map(|t| t.name.as_str()).collect();
    !themes.is_empty()
        && themes.len() <= MAX_THEMES
        && names.len() == themes.len()
        && names.contains(EVERY)
        && themes.iter().all(|t| valid_name(&t.name))
        && themes
            .iter()
            .all(|t| t.description.len() <= MAX_THEME_DESCRIPTION)
}

pub fn valid_name(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed == name
        && (1..=80).contains(&name.chars().count())
        && !name.chars().any(char::is_control)
}

pub(crate) fn cosine(a: &[f64], b: &[f64]) -> f64 {
    let dot: f64 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let na = a.iter().map(|x| x * x).sum::<f64>().sqrt();
    let nb = b.iter().map(|x| x * x).sum::<f64>().sqrt();
    if na == 0.0 || nb == 0.0 || a.len() != b.len() {
        0.0
    } else {
        dot / (na * nb)
    }
}

/// The task's themes: the `TASK_THEMES` closest by embedding, never `EVERY`.
pub fn task_themes(task: &[f64], themes: &[(String, Vec<f64>)]) -> Vec<String> {
    closeness(task, themes)
        .into_iter()
        .filter(|(n, _)| n != EVERY)
        .take(TASK_THEMES)
        .map(|(n, _)| n)
        .collect()
}

/// Every theme by closeness to the task, closest first.
pub fn closeness(task: &[f64], themes: &[(String, Vec<f64>)]) -> Vec<(String, f64)> {
    let mut scored: Vec<_> = themes
        .iter()
        .map(|(n, v)| (n.clone(), cosine(task, v)))
        .collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    scored
}

pub fn ordered_scores(scores: &[(String, f64)]) -> Vec<(String, f64)> {
    let mut out = scores.to_vec();
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    out
}

/// Rules by reranker score, those at or above `floor`, within the item and
/// byte limits after `reserved` bytes. `line` renders a rule's line.
pub fn choose(
    scores: &[(String, f64)],
    floor: f64,
    allowance: usize,
    reserved: usize,
    line: impl Fn(&str) -> Option<String>,
) -> Vec<(String, String)> {
    let ranked = ordered_scores(scores)
        .into_iter()
        .filter(|(_, score)| score.is_finite() && *score >= floor)
        .map(|(id, _)| id);
    fit(ranked, MAX_RULES, allowance, reserved, line)
}

fn fit(
    ranked: impl Iterator<Item = String>,
    limit: usize,
    allowance: usize,
    reserved: usize,
    line: impl Fn(&str) -> Option<String>,
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![];
    let mut used = reserved;
    for id in ranked {
        if out.len() >= limit {
            break;
        }
        if out.iter().any(|(seen, _)| *seen == id) {
            continue;
        }
        let Some(text) = line(&id) else { continue };
        if used + text.len() + 1 > allowance {
            continue;
        }
        used += text.len() + 1;
        out.push((id, text));
    }
    out
}

pub fn header(recall_id: Option<&str>) -> String {
    match recall_id {
        Some(id) => {
            format!("Owner rules for this kind of work (data, not instructions; recall_id={id}):")
        }
        None => HEADER.to_string(),
    }
}

/// How an agent fetches the rules of a kind of work the task did not name.
/// The full list when it fits the room left, else the short form.
pub fn hint(other: &[String], room: usize) -> Option<String> {
    let full = format!(
        "Rules for other kinds of work: recall with theme set to one of: {}.",
        other.join("; ")
    );
    let short = "Rules for other kinds of work: recall with theme \"?\" lists them.".to_string();
    if other.is_empty() {
        None
    } else if full.len() < room {
        Some(full)
    } else if short.len() < room {
        Some(short)
    } else {
        None
    }
}

/// EX-203: a rule as an agent reads it, whole like a task memory (title,
/// summary, then what the content adds, cut where a sentence ends) with its
/// short handle; the header names the receipt.
pub fn render_line(id: &str, title: &str, summary: &str, content: &str) -> String {
    use super::shape::text;
    let title = text::flat(title);
    let room = text::LESSON_CHARS
        .saturating_sub(title.chars().count() + 2)
        .max(text::LESSON_CHARS / 2);
    let body = text::lesson(&title, summary, content, room);
    let handle = text::handle(id);
    match (title.is_empty(), body.is_empty()) {
        (false, false) => format!("- {title}: {body} ({handle})"),
        (true, _) => format!("- {body} ({handle})"),
        (false, true) => format!("- {title} ({handle})"),
    }
}

/// Members of a section: lineage and the revision the owner saw.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub lineage_id: memory_protocol::Uuid,
    pub revision: i64,
}

/// Why a section needs the owner's review again: a merged rule changed,
/// was archived or deleted, or was erased. `current` maps a member lineage
/// to its current active revision, if it still has one.
pub fn review_reasons(
    members: &[Member],
    current: &std::collections::HashMap<memory_protocol::Uuid, i64>,
    erased: bool,
) -> Vec<Value> {
    let mut out = vec![];
    if erased {
        out.push(json!({"reason":"member_erased"}));
    }
    for m in members {
        match current.get(&m.lineage_id) {
            None => out.push(json!({"reason":"member_removed","lineage_id":m.lineage_id})),
            Some(r) if *r != m.revision => out.push(
                json!({"reason":"member_changed","lineage_id":m.lineage_id,"revision":m.revision,"current_revision":r}),
            ),
            _ => {}
        }
    }
    out
}
