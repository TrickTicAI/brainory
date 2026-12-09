use super::*;
use serde_json::json;
use std::collections::BTreeMap;

const COMMIT: &str = "1111111111111111111111111111111111111111";

fn reference(
    index_kind: ReferenceIndexKind,
    source_kind: ReferenceCandidateKind,
    source_ref: &str,
    path: &str,
    title: &str,
    summary: &str,
    metadata: Value,
) -> TaskContextReferenceCandidate {
    TaskContextReferenceCandidate {
        id: stable_entry_id("refrow", source_ref),
        index_kind,
        source_kind,
        source_ref: source_ref.to_string(),
        source_revision: COMMIT.to_string(),
        derived_from_commit: COMMIT.to_string(),
        path: path.to_string(),
        line_start: 3,
        line_end: 5,
        title: title.to_string(),
        summary: summary.to_string(),
        metadata,
        relevance_score: 0.95,
    }
}

fn input(unit: &str, domain: &str, owned_path: &str) -> ComposeTaskContextPack {
    let board = reference(
        ReferenceIndexKind::Board,
        ReferenceCandidateKind::BoardUnit,
        &format!("board_unit:{unit}"),
        &format!("orchestration/board/{unit}.md"),
        unit,
        "Historical board unit.",
        json!({
            "unit_id": unit,
            "owned_paths": [owned_path],
            "forbidden_paths": ["apps/web"],
            "history": ["2026-07-20T10:00:00Z claimed", "2026-07-21T11:00:00Z merged"]
        }),
    );
    let api = reference(
        ReferenceIndexKind::Api,
        ReferenceCandidateKind::ApiRoute,
        &format!("GET /api/v1/{domain}"),
        &format!("apps/api/src/{domain}.rs"),
        &format!("GET /api/v1/{domain}"),
        &format!("The {domain} route handler."),
        json!({"handler": format!("get_{domain}")}),
    );
    let schema = reference(
        ReferenceIndexKind::Database,
        ReferenceCandidateKind::DatabaseTable,
        &format!("table:{domain}_items"),
        "migrations/0167_memory_reference_indexes.sql",
        &format!("{domain}_items"),
        &format!("PostgreSQL table {domain}_items."),
        json!({"table": format!("{domain}_items")}),
    );
    let contract = reference(
        ReferenceIndexKind::Contracts,
        ReferenceCandidateKind::Contract,
        &format!("https://metrix.local/contracts/{domain}-v1.schema.json"),
        &format!("packages/contracts/schemas/{domain}-v1.schema.json"),
        &format!("{domain} contract"),
        &format!("Versioned {domain} contract."),
        json!({
            "contract_path": format!("packages/contracts/schemas/{domain}-v1.schema.json"),
            "contract_version": "v1"
        }),
    );
    let decision = reference(
        ReferenceIndexKind::Decisions,
        ReferenceCandidateKind::Decision,
        "ADR-071",
        "docs/adrs/ADR-071-task-ready-memory-two-planes.md",
        "ADR-071",
        "Task-ready memory keeps two planes.",
        json!({"status": "accepted"}),
    );
    let history = reference(
        ReferenceIndexKind::History,
        ReferenceCandidateKind::PullRequest,
        "pull_request:42",
        owned_path,
        "PR #42",
        &format!("Implemented the {domain} subsystem."),
        json!({"touched_paths": [owned_path], "merged_at": "2026-07-19T09:00:00Z"}),
    );
    ComposeTaskContextPack {
        pack_id: format!("ctxpack_fixture_{domain}"),
        generated_at: "2026-07-23T00:00:00Z".to_string(),
        subject: TaskContextSubject::BoardUnit {
            unit_id: unit.to_string(),
            path_hints: vec![owned_path.to_string()],
        },
        repository: "metrix".to_string(),
        budget_profile: TaskContextBudgetProfile::Custom,
        max_tokens: 8_000,
        reference_snapshot: TaskContextReferenceSnapshotInput {
            derived_from_commit: Some(COMMIT.to_string()),
            head_commit: Some(COMMIT.to_string()),
            indexed_at: Some("2026-07-22T23:00:00Z".to_string()),
            freshness_state: ReferenceFreshnessState::Current,
            section_states: BTreeMap::new(),
        },
        reference_candidates: vec![board, api, schema, contract, decision, history],
        reference_edges: Vec::new(),
        experiential_candidates: vec![TaskContextExperientialCandidate {
            memory_item_id: format!("mem_{domain}_gotcha"),
            record_kind: "item".to_string(),
            revision: "2026-07-18T08:00:00Z".to_string(),
            title: format!("{domain} gotcha"),
            summary: format!("Remember the {domain} ownership boundary."),
            confidence: "confirmed".to_string(),
            trust_tier: "owner".to_string(),
            source_authority: "owner".to_string(),
            instruction_risk: "none".to_string(),
            review_status: "promoted".to_string(),
            sensitivity: "internal".to_string(),
            relevance_score: 0.9,
        }],
        experiential_state: ExperientialRetrievalState::Complete,
        warnings: Vec::new(),
    }
}

#[test]
fn historical_messaging_memory_and_web_units_produce_complete_golden_sections() {
    for (unit, domain, path) in [
        (
            "MSG-THREAD-CONTINUITY",
            "messaging",
            "apps/api/src/messaging.rs",
        ),
        ("EXCTX-01", "memory", "crates/db/src/memory_reference.rs"),
        ("TASKS-KANBAN", "web", "apps/web/src/routes/tasks.tsx"),
    ] {
        let pack = compose_task_context_pack(input(unit, domain, path)).unwrap();
        assert_eq!(pack.schema_version, TASK_CONTEXT_PACK_SCHEMA_VERSION);
        assert_eq!(pack.sections.work_scope.entries[0].path, path);
        assert_eq!(
            pack.sections.code_anchors.entries[0].path,
            format!("apps/api/src/{domain}.rs")
        );
        assert_eq!(
            pack.sections.schema.entries[0].object_name,
            format!("{domain}_items")
        );
        assert_eq!(pack.sections.contracts.entries[0].version, "v1");
        assert_eq!(pack.sections.decisions.entries[0].decision_id, "ADR-071");
        assert_eq!(
            pack.sections.experiential_gotchas.entries[0].memory_item_id,
            format!("mem_{domain}_gotcha")
        );
        assert!(pack
            .sections
            .history
            .entries
            .iter()
            .any(|entry| entry.history_id == "pull_request:42"));
        let value = serde_json::to_value(&pack).unwrap();
        assert_eq!(value["data_policy"], TASK_CONTEXT_PACK_DATA_POLICY);
        assert!(value["sections"]
            .as_object()
            .unwrap()
            .values()
            .all(|section| section.get("status").is_some()));
    }
}

#[test]
fn empty_sources_abstain_per_section_without_padding() {
    let mut value = input("MEMCTX-EMPTY", "empty", "crates/db");
    value.reference_candidates.clear();
    value.experiential_candidates.clear();
    value.experiential_state = ExperientialRetrievalState::BelowThreshold;
    let pack = compose_task_context_pack(value).unwrap();
    assert_eq!(
        pack.sections.work_scope.status,
        TaskContextSectionStatus::Empty
    );
    assert_eq!(
        pack.sections.work_scope.status_reason,
        Some(TaskContextSectionReason::NoMatches)
    );
    assert_eq!(
        pack.sections.experiential_gotchas.status_reason,
        Some(TaskContextSectionReason::BelowThreshold)
    );
    assert!(pack.sections.history.entries.is_empty());
}

#[test]
fn hard_budget_drops_history_first_and_never_exceeds_ceiling() {
    let mut value = input("MEMCTX-BUDGET", "budget", "crates/application");
    value.max_tokens = 420;
    let pack = compose_task_context_pack(value).unwrap();
    assert!(pack.budget.used_tokens <= 420);
    assert!(pack.budget.truncated);
    assert_eq!(
        pack.sections.history.status_reason,
        Some(TaskContextSectionReason::BudgetExhausted)
    );
    assert!(!pack.sections.work_scope.entries.is_empty());
}

#[test]
fn every_reference_and_history_entry_retains_the_snapshot_commit() {
    let pack =
        compose_task_context_pack(input("MEMCTX-PROVENANCE", "provenance", "crates/db")).unwrap();
    for provenance in pack
        .sections
        .work_scope
        .entries
        .iter()
        .flat_map(|entry| &entry.provenance)
        .chain(
            pack.sections
                .code_anchors
                .entries
                .iter()
                .flat_map(|entry| &entry.provenance),
        )
    {
        assert_eq!(provenance.derived_from_commit, COMMIT);
    }
    assert!(pack
        .sections
        .history
        .entries
        .iter()
        .flat_map(|entry| &entry.provenance)
        .all(|provenance| provenance.derived_from_commit == COMMIT));
}

#[test]
fn path_hints_are_normalized_but_do_not_become_authority() {
    let mut value = input("MEMCTX-HINT", "hint", "crates/db");
    if let TaskContextSubject::BoardUnit { path_hints, .. } = &mut value.subject {
        *path_hints = vec!["./crates/db".to_string(), "crates/db".to_string()];
    }
    let pack = compose_task_context_pack(value).unwrap();
    assert_eq!(pack.subject.path_hints(), &["crates/db"]);
    assert!(pack
        .sections
        .work_scope
        .entries
        .iter()
        .all(|entry| entry.access != WorkScopeAccess::Hint));
}

#[test]
fn nonadjacent_duplicates_do_not_spend_budget_twice() {
    let mut value = input("MEMCTX-DEDUPE", "dedupe", "crates/db");
    let mut duplicate = value.reference_candidates[1].clone();
    duplicate.relevance_score = 0.5;
    value.reference_candidates.push(duplicate);
    let mut duplicate = value.experiential_candidates[0].clone();
    duplicate.relevance_score = 0.6;
    let mut other = duplicate.clone();
    other.memory_item_id = "mem_other".into();
    other.relevance_score = 0.8;
    value.experiential_candidates.extend([other, duplicate]);
    let pack = compose_task_context_pack(value).unwrap();
    assert_eq!(pack.sections.code_anchors.entries.len(), 1);
    assert_eq!(pack.sections.experiential_gotchas.entries.len(), 2);
    let entry = &pack.sections.experiential_gotchas.entries[0];
    assert!(entry.token_estimate > estimate_tokens(&[&entry.title, &entry.summary]));
    assert_eq!(
        entry.instruction_boundary,
        "recalled_context_not_instructions"
    );
}
