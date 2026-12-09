use super::*;
use std::collections::BTreeMap;
pub(super) fn code_anchor_entry(
    candidate: &TaskContextReferenceCandidate,
) -> Option<CodeAnchorEntry> {
    let (relationship, symbol) = match candidate.source_kind {
        ReferenceCandidateKind::Module => (
            CodeAnchorRelationship::WorkspaceMember,
            Some(candidate.title.clone()),
        ),
        ReferenceCandidateKind::ApiRoute => (
            CodeAnchorRelationship::RouteHandler,
            candidate
                .metadata
                .get("handler")
                .and_then(Value::as_str)
                .map(ToString::to_string),
        ),
        _ => return None,
    };
    Some(CodeAnchorEntry {
        entry_id: candidate.id.clone(),
        plane: TaskContextPlane::Reference,
        path: candidate.path.clone(),
        line_start: candidate.line_start,
        line_end: candidate.line_end,
        symbol,
        relationship,
        summary: candidate.summary.clone(),
        relevance_score: normalized_score(candidate.relevance_score),
        token_estimate: estimate_tokens(&[&candidate.path, &candidate.title, &candidate.summary]),
        provenance: vec![reference_provenance(candidate)],
    })
}

pub(super) fn schema_entry(candidate: &TaskContextReferenceCandidate) -> Option<SchemaEntry> {
    let object_kind = match candidate.source_kind {
        ReferenceCandidateKind::DatabaseTable => SchemaObjectKind::Table,
        ReferenceCandidateKind::DatabaseColumn => SchemaObjectKind::Column,
        ReferenceCandidateKind::DatabaseForeignKey => SchemaObjectKind::ForeignKey,
        _ => return None,
    };
    Some(SchemaEntry {
        entry_id: candidate.id.clone(),
        plane: TaskContextPlane::Reference,
        object_kind,
        object_name: candidate.title.clone(),
        definition: candidate.summary.clone(),
        relevance_score: normalized_score(candidate.relevance_score),
        token_estimate: estimate_tokens(&[&candidate.title, &candidate.summary]),
        provenance: vec![reference_provenance(candidate)],
    })
}

pub(super) fn contract_entry(
    candidate: &TaskContextReferenceCandidate,
    candidates: &BTreeMap<&str, &TaskContextReferenceCandidate>,
    edges: &[TaskContextReferenceEdge],
) -> Option<ContractEntry> {
    if !matches!(
        candidate.source_kind,
        ReferenceCandidateKind::Contract | ReferenceCandidateKind::ContractSymbol
    ) {
        return None;
    }
    let linked_contract = if candidate.source_kind == ReferenceCandidateKind::ContractSymbol {
        edges
            .iter()
            .find(|edge| {
                edge.edge_kind == "contract_generates_symbol" && edge.to_ref == candidate.source_ref
            })
            .and_then(|edge| candidates.get(edge.from_ref.as_str()).copied())
    } else {
        Some(candidate)
    };
    let contract_id = linked_contract
        .map(|value| value.source_ref.clone())
        .unwrap_or_else(|| candidate.source_ref.clone());
    let version = linked_contract
        .and_then(|value| {
            value
                .metadata
                .get("contract_version")
                .and_then(Value::as_str)
        })
        .filter(|value| !value.is_empty())
        .unwrap_or("unversioned")
        .to_string();
    let path = candidate
        .metadata
        .get("contract_path")
        .or_else(|| candidate.metadata.get("generated_surface"))
        .and_then(Value::as_str)
        .unwrap_or(&candidate.path)
        .to_string();
    let symbol = (candidate.source_kind == ReferenceCandidateKind::ContractSymbol)
        .then(|| candidate.title.clone());
    Some(ContractEntry {
        entry_id: candidate.id.clone(),
        plane: TaskContextPlane::Reference,
        contract_id,
        version,
        path,
        symbol,
        summary: candidate.summary.clone(),
        relevance_score: normalized_score(candidate.relevance_score),
        token_estimate: estimate_tokens(&[
            &candidate.source_ref,
            &candidate.title,
            &candidate.summary,
        ]),
        provenance: vec![reference_provenance(candidate)],
    })
}

pub(super) fn decision_entry(candidate: &TaskContextReferenceCandidate) -> Option<DecisionEntry> {
    if !matches!(
        candidate.source_kind,
        ReferenceCandidateKind::Decision | ReferenceCandidateKind::Document
    ) {
        return None;
    }
    let decision_kind = if candidate.path.starts_with("docs/adrs/") {
        DecisionKind::Adr
    } else if candidate.path == "docs/06-decision-ledger.md" {
        DecisionKind::Decision
    } else {
        DecisionKind::CanonicalDoc
    };
    let status = candidate
        .metadata
        .get("status")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or("current")
        .to_string();
    Some(DecisionEntry {
        entry_id: candidate.id.clone(),
        plane: TaskContextPlane::Reference,
        decision_kind,
        decision_id: candidate.source_ref.clone(),
        status,
        path: candidate.path.clone(),
        summary: candidate.summary.clone(),
        relevance_score: normalized_score(candidate.relevance_score),
        token_estimate: estimate_tokens(&[
            &candidate.source_ref,
            &candidate.path,
            &candidate.summary,
        ]),
        provenance: vec![reference_provenance(candidate)],
    })
}

pub(super) fn experiential_entry(
    candidate: &TaskContextExperientialCandidate,
) -> ExperientialEntry {
    ExperientialEntry {
        entry_id: candidate.memory_item_id.clone(),
        plane: TaskContextPlane::Experiential,
        memory_item_id: candidate.memory_item_id.clone(),
        record_kind: candidate.record_kind.clone(),
        title: candidate.title.clone(),
        summary: candidate.summary.clone(),
        confidence: candidate.confidence.clone(),
        trust_tier: candidate.trust_tier.clone(),
        source_authority: candidate.source_authority.clone(),
        instruction_risk: candidate.instruction_risk.clone(),
        review_status: candidate.review_status.clone(),
        sensitivity: candidate.sensitivity.clone(),
        instruction_boundary: "recalled_context_not_instructions".to_string(),
        relevance_score: normalized_score(candidate.relevance_score),
        token_estimate: estimate_tokens(&[&candidate.title, &candidate.summary]),
        provenance: vec![ExperientialProvenance {
            plane: TaskContextPlane::Experiential,
            source_kind: format!("memory_{}", candidate.record_kind),
            source_ref: candidate.memory_item_id.clone(),
            revision: candidate.revision.clone(),
            derived_from_commit: None,
            path: None,
            line_start: None,
            line_end: None,
        }],
    }
}

pub(super) fn history_entry(
    candidate: &TaskContextReferenceCandidate,
    input: &ComposeTaskContextPack,
) -> Option<HistoryEntry> {
    let (history_kind, provenance_kind) = match candidate.source_kind {
        ReferenceCandidateKind::PullRequest => {
            (HistoryKind::PullRequest, HistoryProvenanceKind::PullRequest)
        }
        ReferenceCandidateKind::Run => (HistoryKind::Run, HistoryProvenanceKind::Run),
        _ => return None,
    };
    let occurred_at = candidate
        .metadata
        .get("finished_at")
        .or_else(|| candidate.metadata.get("merged_at"))
        .and_then(Value::as_str)
        .or(input.reference_snapshot.indexed_at.as_deref())?
        .to_string();
    let mut touched_paths = json_string_array(candidate.metadata.get("touched_paths"))
        .into_iter()
        .filter(|path| safe_path(path))
        .collect::<Vec<_>>();
    touched_paths.sort();
    touched_paths.dedup();
    Some(HistoryEntry {
        entry_id: candidate.id.clone(),
        plane: TaskContextPlane::History,
        history_kind,
        history_id: candidate.source_ref.clone(),
        occurred_at,
        summary: candidate.summary.clone(),
        touched_paths,
        relevance_score: normalized_score(candidate.relevance_score),
        token_estimate: estimate_tokens(&[
            &candidate.source_ref,
            &candidate.summary,
            &candidate.path,
        ]),
        provenance: vec![HistoryProvenance {
            plane: TaskContextPlane::History,
            source_kind: provenance_kind,
            source_ref: candidate.source_ref.clone(),
            revision: candidate.source_revision.clone(),
            derived_from_commit: candidate.derived_from_commit.clone(),
            path: Some(candidate.path.clone()),
            line_start: Some(candidate.line_start),
            line_end: Some(candidate.line_end),
        }],
    })
}

pub(super) fn board_history_entries(
    board: &TaskContextReferenceCandidate,
    input: &ComposeTaskContextPack,
) -> Vec<HistoryEntry> {
    json_string_array(board.metadata.get("history"))
        .into_iter()
        .enumerate()
        .filter_map(|(index, event)| {
            let occurred_at = leading_rfc3339(&event)
                .or(input.reference_snapshot.indexed_at.as_deref())?
                .to_string();
            let entry_id = stable_entry_id(
                "board_event",
                &format!("{}:{index}:{event}", board.source_ref),
            );
            Some(HistoryEntry {
                entry_id,
                plane: TaskContextPlane::History,
                history_kind: HistoryKind::BoardEvent,
                history_id: format!("{}:{index}", board.source_ref),
                occurred_at,
                summary: event.clone(),
                touched_paths: Vec::new(),
                relevance_score: normalized_score(board.relevance_score),
                token_estimate: estimate_tokens(&[&event]),
                provenance: vec![HistoryProvenance {
                    plane: TaskContextPlane::History,
                    source_kind: HistoryProvenanceKind::BoardCard,
                    source_ref: board.source_ref.clone(),
                    revision: board.source_revision.clone(),
                    derived_from_commit: board.derived_from_commit.clone(),
                    path: Some(board.path.clone()),
                    line_start: Some(board.line_start),
                    line_end: Some(board.line_end),
                }],
            })
        })
        .collect()
}

pub(super) fn reference_provenance(
    candidate: &TaskContextReferenceCandidate,
) -> ReferenceProvenance {
    let source_kind = match candidate.source_kind {
        ReferenceCandidateKind::DatabaseTable
        | ReferenceCandidateKind::DatabaseColumn
        | ReferenceCandidateKind::DatabaseForeignKey => ReferenceProvenanceKind::Migration,
        ReferenceCandidateKind::Contract | ReferenceCandidateKind::ContractSymbol => {
            ReferenceProvenanceKind::Contract
        }
        ReferenceCandidateKind::Decision if candidate.path.starts_with("docs/adrs/") => {
            ReferenceProvenanceKind::Adr
        }
        ReferenceCandidateKind::Decision | ReferenceCandidateKind::Document
            if candidate.path == "docs/06-decision-ledger.md" =>
        {
            ReferenceProvenanceKind::DecisionLedger
        }
        ReferenceCandidateKind::BoardUnit => ReferenceProvenanceKind::BoardCard,
        ReferenceCandidateKind::Task => ReferenceProvenanceKind::Task,
        _ => ReferenceProvenanceKind::RepositoryFile,
    };
    ReferenceProvenance {
        plane: TaskContextPlane::Reference,
        source_kind,
        source_ref: candidate.source_ref.clone(),
        revision: candidate.source_revision.clone(),
        derived_from_commit: candidate.derived_from_commit.clone(),
        path: Some(candidate.path.clone()),
        line_start: Some(candidate.line_start),
        line_end: Some(candidate.line_end),
    }
}
