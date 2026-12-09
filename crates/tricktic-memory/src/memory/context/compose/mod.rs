//! Deterministic composition ported from Metrix 2f02e08c.
use memory_protocol::memory::context::*;
use serde_json::Value;
use sha2::{Digest, Sha256};
use thiserror::Error;

mod budget;
mod entries;
mod helpers;
mod sections;
use budget::*;
use entries::*;
use helpers::*;
use sections::*;
const MAX_PATH_HINTS: usize = 64;
const MAX_FREE_TEXT_CHARS: usize = 8_000;
const MAX_REPOSITORY_CHARS: usize = 320;
const MAX_PACK_ID_CHARS: usize = 136;
const MAX_SECTION_ENTRIES: usize = 256;
trait BudgetedEntry {
    fn token_estimate(&self) -> u32;
}

macro_rules! budgeted_entry {
    ($($type:ty),+ $(,)?) => {
        $(
            impl BudgetedEntry for $type {
                fn token_estimate(&self) -> u32 {
                    self.token_estimate
                }
            }
        )+
    };
}

budgeted_entry!(
    WorkScopeEntry,
    CodeAnchorEntry,
    SchemaEntry,
    ContractEntry,
    DecisionEntry,
    ExperientialEntry,
    HistoryEntry,
);

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum TaskContextPackError {
    #[error("invalid task-context input: {0}")]
    InvalidInput(&'static str),
    #[error("task-context budget {max_tokens} cannot fit non-droppable work scope ({required_tokens} tokens)")]
    WorkScopeExceedsBudget {
        max_tokens: u32,
        required_tokens: u32,
    },
}

pub fn compose_task_context_pack(
    input: ComposeTaskContextPack,
) -> Result<TaskContextPack, TaskContextPackError> {
    compose_with_receipt(input, None)
}

pub(super) fn compose_with_receipt(
    input: ComposeTaskContextPack,
    receipt: Option<&str>,
) -> Result<TaskContextPack, TaskContextPackError> {
    compose_with_bounded_receipts(input, receipt, &std::collections::BTreeMap::new())
}
pub(super) fn compose_with_bounded_receipts(
    mut input: ComposeTaskContextPack,
    receipt: Option<&str>,
    bounded: &std::collections::BTreeMap<String, String>,
) -> Result<TaskContextPack, TaskContextPackError> {
    normalize_and_validate(&mut input, bounded)?;
    let snapshot = TaskContextReferenceSnapshot {
        repository: input.repository.clone(),
        derived_from_commit: input.reference_snapshot.derived_from_commit.clone(),
        head_commit: input.reference_snapshot.head_commit.clone(),
        indexed_at: input.reference_snapshot.indexed_at.clone(),
        freshness_state: input.reference_snapshot.freshness_state,
    };
    let allocations = section_allocations(input.max_tokens);
    let mut sections = build_sections(&input, &allocations);
    if let Some(receipt) = receipt {
        // Budget delivery provenance before trimming. The public v1 pack
        // schema already supports arbitrary versioned experiential sources.
        for entry in &mut sections.experiential_gotchas.entries {
            let bounded_receipt = bounded.get(&entry.memory_item_id);
            let receipt = bounded_receipt.map(String::as_str).unwrap_or(receipt);
            entry.token_estimate = entry
                .token_estimate
                .saturating_add(estimate_tokens(&[receipt]));
            entry.provenance.push(ExperientialProvenance {
                plane: TaskContextPlane::Experiential,
                source_kind: if bounded_receipt.is_some() {
                    "memory_bounded_recall_attempt_v1"
                } else {
                    "memory_recall_receipt_v1"
                }
                .into(),
                source_ref: receipt.into(),
                revision: "1".into(),
                derived_from_commit: None,
                path: None,
                line_start: None,
                line_end: None,
            });
        }
    }
    account_qualified_entries(&mut sections);
    apply_section_allocations(&mut sections);
    apply_hard_budget(&mut sections, input.max_tokens)?;
    if !bounded.is_empty()
        && bounded.keys().any(|id| {
            !sections
                .experiential_gotchas
                .entries
                .iter()
                .any(|e| &e.memory_item_id == id)
        })
    {
        sections
            .experiential_gotchas
            .entries
            .retain(|e| !bounded.contains_key(&e.memory_item_id));
        update_used_tokens(&mut sections);
        input.warnings.push(
            "Bounded recall abstained: complete qualified evidence does not fit the shared budget."
                .into(),
        );
    }
    finalize_section_states(&mut sections, &input);

    let used_tokens = sections_used_tokens(&sections);
    let truncated = sections_omitted_entries(&sections) > 0;
    let mut warnings = input
        .warnings
        .into_iter()
        .map(|warning| warning.trim().to_string())
        .filter(|warning| !warning.is_empty())
        .collect::<Vec<_>>();
    match snapshot.freshness_state {
        ReferenceFreshnessState::Current => {}
        ReferenceFreshnessState::Stale => {
            warnings.push("derived reference index is stale".to_string())
        }
        ReferenceFreshnessState::Partial => {
            warnings.push("derived reference index is partial".to_string())
        }
        ReferenceFreshnessState::Unavailable => {
            warnings.push("derived reference index is unavailable".to_string())
        }
    }
    if truncated {
        warnings.push("one or more context entries were omitted by the token budget".to_string());
    }
    warnings.sort();
    warnings.dedup();
    warnings.truncate(32);

    Ok(TaskContextPack {
        recall_composition: None,
        schema_version: TASK_CONTEXT_PACK_SCHEMA_VERSION.to_string(),
        pack_id: input.pack_id,
        data_policy: TASK_CONTEXT_PACK_DATA_POLICY.to_string(),
        subject: input.subject,
        generated_at: input.generated_at,
        reference_snapshot: snapshot,
        budget: TaskContextPackBudget {
            profile: input.budget_profile,
            estimator: TASK_CONTEXT_TOKEN_ESTIMATOR.to_string(),
            max_tokens: input.max_tokens,
            used_tokens,
            truncated,
            drop_order: TASK_CONTEXT_DROP_ORDER.to_vec(),
            section_allocations: allocations,
        },
        sections,
        warnings,
    })
}

fn normalize_and_validate(
    input: &mut ComposeTaskContextPack,
    bounded: &std::collections::BTreeMap<String, String>,
) -> Result<(), TaskContextPackError> {
    input.pack_id = input.pack_id.trim().to_string();
    if !input.pack_id.starts_with("ctxpack_")
        || input.pack_id.len() > MAX_PACK_ID_CHARS
        || input.pack_id.len() < 16
        || !input
            .pack_id
            .chars()
            .all(|value| value.is_ascii_alphanumeric() || matches!(value, '_' | '-'))
    {
        return Err(TaskContextPackError::InvalidInput("pack_id"));
    }
    input.repository = input.repository.trim().to_string();
    if input.repository.is_empty() || input.repository.chars().count() > MAX_REPOSITORY_CHARS {
        return Err(TaskContextPackError::InvalidInput("repository"));
    }
    if input.generated_at.trim().is_empty() || input.max_tokens == 0 {
        return Err(TaskContextPackError::InvalidInput(
            "generated_at_or_max_tokens",
        ));
    }
    match &mut input.subject {
        TaskContextSubject::Task { task_id, .. } => {
            *task_id = task_id.trim().to_string();
            if !valid_prefixed_id(task_id, "task_")
                && task_id.parse::<memory_protocol::Uuid>().is_err()
            {
                return Err(TaskContextPackError::InvalidInput("task_id"));
            }
        }
        TaskContextSubject::BoardUnit { unit_id, .. } => {
            *unit_id = unit_id.trim().to_string();
            if unit_id.len() < 2
                || unit_id.len() > 128
                || !unit_id
                    .chars()
                    .all(|value| value.is_ascii_alphanumeric() || matches!(value, '.' | '_' | '-'))
            {
                return Err(TaskContextPackError::InvalidInput("board_unit"));
            }
        }
        TaskContextSubject::FreeText { text, .. } => {
            *text = text.trim().to_string();
            if text.is_empty() || text.chars().count() > MAX_FREE_TEXT_CHARS {
                return Err(TaskContextPackError::InvalidInput("free_text"));
            }
        }
    }
    let hints = input.subject.path_hints_mut();
    for hint in hints.iter_mut() {
        *hint = normalize_path(hint)?;
    }
    hints.sort();
    hints.dedup();
    if hints.len() > MAX_PATH_HINTS {
        return Err(TaskContextPackError::InvalidInput("path_hints"));
    }
    for commit in [
        input.reference_snapshot.derived_from_commit.as_deref(),
        input.reference_snapshot.head_commit.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        if !valid_commit(commit) {
            return Err(TaskContextPackError::InvalidInput(
                "reference_snapshot_commit",
            ));
        }
    }
    input.reference_candidates.retain(|candidate| {
        valid_commit(&candidate.derived_from_commit)
            && safe_path(&candidate.path)
            && candidate.line_start >= 1
            && candidate.line_end >= candidate.line_start
            && candidate.relevance_score.is_finite()
            && candidate.relevance_score >= TASK_CONTEXT_REFERENCE_MIN_RELEVANCE
    });
    input.experiential_candidates.retain(|candidate| {
        valid_prefixed_id(&candidate.memory_item_id, "mem_")
            && candidate.relevance_score.is_finite()
            && (candidate.relevance_score >= TASK_CONTEXT_EXPERIENTIAL_MIN_RELEVANCE
                || bounded.contains_key(&candidate.memory_item_id))
            && matches!(
                candidate.confidence.as_str(),
                "confirmed" | "likely" | "uncertain" | "outdated"
            )
            && matches!(candidate.trust_tier.as_str(), "owner" | "derived_trusted")
            && matches!(
                candidate.sensitivity.as_str(),
                "normal" | "internal" | "sensitive"
            )
    });
    input.reference_candidates.sort_by(compare_reference);
    let mut reference_ids = std::collections::BTreeSet::new();
    input
        .reference_candidates
        .retain(|c| reference_ids.insert(c.id.clone()));
    input.experiential_candidates.sort_by(|left, right| {
        right
            .relevance_score
            .total_cmp(&left.relevance_score)
            .then(left.memory_item_id.cmp(&right.memory_item_id))
    });
    let mut memory_ids = std::collections::BTreeSet::new();
    input
        .experiential_candidates
        .retain(|c| memory_ids.insert(c.memory_item_id.clone()));
    Ok(())
}

#[cfg(test)]
mod tests;
