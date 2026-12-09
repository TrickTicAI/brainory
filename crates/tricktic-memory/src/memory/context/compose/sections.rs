use super::*;
use std::collections::BTreeMap;
pub(super) fn build_sections(
    input: &ComposeTaskContextPack,
    allocations: &TaskContextSectionAllocations,
) -> TaskContextSections {
    let mut work_scope = Vec::new();
    let board_row = match &input.subject {
        TaskContextSubject::BoardUnit { unit_id, .. } => {
            input.reference_candidates.iter().find(|candidate| {
                candidate.source_kind == ReferenceCandidateKind::BoardUnit
                    && candidate
                        .metadata
                        .get("unit_id")
                        .and_then(Value::as_str)
                        .is_some_and(|value| value == unit_id)
            })
        }
        _ => None,
    };
    if let Some(board) = board_row {
        for (access, key, label) in [
            (WorkScopeAccess::Owned, "owned_paths", "Owned"),
            (WorkScopeAccess::Forbidden, "forbidden_paths", "Forbidden"),
        ] {
            for path in json_string_array(board.metadata.get(key)) {
                if !safe_path(&path) {
                    continue;
                }
                let summary = format!("{label} by board unit {}.", board.title);
                work_scope.push(WorkScopeEntry {
                    entry_id: stable_entry_id("scope", &format!("{key}:{path}")),
                    plane: TaskContextPlane::Reference,
                    path: path.clone(),
                    access,
                    pattern: path.contains('*'),
                    token_estimate: estimate_tokens(&[&path, &summary]),
                    summary,
                    relevance_score: 1.0,
                    provenance: vec![reference_provenance(board)],
                });
            }
        }
    }
    work_scope.sort_by(|left, right| {
        left.access
            .cmp(&right.access)
            .then(left.path.cmp(&right.path))
    });
    work_scope.dedup_by(|left, right| left.access == right.access && left.path == right.path);

    let mut code_anchors = input
        .reference_candidates
        .iter()
        .filter_map(code_anchor_entry)
        .collect::<Vec<_>>();
    sort_and_limit(&mut code_anchors, |entry| {
        (entry.relevance_score, entry.entry_id.as_str())
    });

    let mut schema = input
        .reference_candidates
        .iter()
        .filter_map(schema_entry)
        .collect::<Vec<_>>();
    sort_and_limit(&mut schema, |entry| {
        (entry.relevance_score, entry.entry_id.as_str())
    });

    let contracts_by_ref = input
        .reference_candidates
        .iter()
        .map(|candidate| (candidate.source_ref.as_str(), candidate))
        .collect::<BTreeMap<_, _>>();
    let mut contracts = input
        .reference_candidates
        .iter()
        .filter_map(|candidate| {
            contract_entry(candidate, &contracts_by_ref, &input.reference_edges)
        })
        .collect::<Vec<_>>();
    sort_and_limit(&mut contracts, |entry| {
        (entry.relevance_score, entry.entry_id.as_str())
    });

    let mut decisions = input
        .reference_candidates
        .iter()
        .filter_map(decision_entry)
        .collect::<Vec<_>>();
    sort_and_limit(&mut decisions, |entry| {
        (entry.relevance_score, entry.entry_id.as_str())
    });

    let mut experiential_gotchas = input
        .experiential_candidates
        .iter()
        .map(experiential_entry)
        .collect::<Vec<_>>();
    sort_and_limit(&mut experiential_gotchas, |entry| {
        (entry.relevance_score, entry.entry_id.as_str())
    });

    let mut history = input
        .reference_candidates
        .iter()
        .filter_map(|candidate| history_entry(candidate, input))
        .collect::<Vec<_>>();
    if let Some(board) = board_row {
        history.extend(board_history_entries(board, input));
    }
    sort_and_limit(&mut history, |entry| {
        (entry.relevance_score, entry.entry_id.as_str())
    });

    TaskContextSections {
        work_scope: initial_section(work_scope, allocations.work_scope),
        code_anchors: initial_section(code_anchors, allocations.code_anchors),
        schema: initial_section(schema, allocations.schema),
        contracts: initial_section(contracts, allocations.contracts),
        decisions: initial_section(decisions, allocations.decisions),
        experiential_gotchas: initial_section(
            experiential_gotchas,
            allocations.experiential_gotchas,
        ),
        history: initial_section(history, allocations.history),
    }
}
