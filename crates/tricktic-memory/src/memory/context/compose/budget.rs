use super::*;
pub(super) fn initial_section<T: BudgetedEntry>(
    entries: Vec<T>,
    allocated_tokens: u32,
) -> TaskContextSection<T> {
    TaskContextSection {
        status: TaskContextSectionStatus::Empty,
        status_reason: Some(TaskContextSectionReason::NoMatches),
        budget: TaskContextSectionBudget {
            allocated_tokens,
            used_tokens: entries.iter().map(BudgetedEntry::token_estimate).sum(),
            omitted_entries: 0,
        },
        entries,
    }
}

pub(super) fn apply_section_allocations(sections: &mut TaskContextSections) {
    trim_to_allocation(&mut sections.code_anchors);
    trim_to_allocation(&mut sections.schema);
    trim_to_allocation(&mut sections.contracts);
    trim_to_allocation(&mut sections.decisions);
    trim_to_allocation(&mut sections.experiential_gotchas);
    trim_to_allocation(&mut sections.history);
    update_used_tokens(sections);
}

pub(super) fn trim_to_allocation<T: BudgetedEntry>(section: &mut TaskContextSection<T>) {
    // Entries already have relevance order and include their qualifications
    // and provenance in the cost. An oversized early entry must not evict
    // every later fact that fits. Keep whole entries in their original order;
    // this neither admits rejected evidence nor changes the section's budget.
    let mut remaining = section.budget.allocated_tokens;
    section.entries.retain(|entry| {
        let cost = entry.token_estimate();
        if cost <= remaining {
            remaining -= cost;
            true
        } else {
            section.budget.omitted_entries = section.budget.omitted_entries.saturating_add(1);
            false
        }
    });
}

pub(super) fn apply_hard_budget(
    sections: &mut TaskContextSections,
    max_tokens: u32,
) -> Result<(), TaskContextPackError> {
    let work_scope_tokens = section_used_tokens(&sections.work_scope);
    if work_scope_tokens > max_tokens {
        return Err(TaskContextPackError::WorkScopeExceedsBudget {
            max_tokens,
            required_tokens: work_scope_tokens,
        });
    }
    while sections_used_tokens(sections) > max_tokens {
        let dropped = drop_one(&mut sections.history)
            || drop_one(&mut sections.experiential_gotchas)
            || drop_one(&mut sections.decisions)
            || drop_one(&mut sections.schema)
            || drop_one(&mut sections.contracts)
            || drop_one(&mut sections.code_anchors);
        if !dropped {
            return Err(TaskContextPackError::WorkScopeExceedsBudget {
                max_tokens,
                required_tokens: work_scope_tokens,
            });
        }
    }
    update_used_tokens(sections);
    Ok(())
}

pub(super) fn drop_one<T>(section: &mut TaskContextSection<T>) -> bool {
    if section.entries.pop().is_some() {
        section.budget.omitted_entries = section.budget.omitted_entries.saturating_add(1);
        true
    } else {
        false
    }
}

pub(super) fn finalize_section_states(
    sections: &mut TaskContextSections,
    input: &ComposeTaskContextPack,
) {
    finalize_reference_section(
        &mut sections.work_scope,
        ReferenceIndexKind::Board,
        input,
        matches!(input.subject, TaskContextSubject::BoardUnit { .. }),
    );
    finalize_reference_section(
        &mut sections.code_anchors,
        ReferenceIndexKind::Repository,
        input,
        true,
    );
    finalize_reference_section(
        &mut sections.schema,
        ReferenceIndexKind::Database,
        input,
        true,
    );
    finalize_reference_section(
        &mut sections.contracts,
        ReferenceIndexKind::Contracts,
        input,
        true,
    );
    finalize_reference_section(
        &mut sections.decisions,
        ReferenceIndexKind::Decisions,
        input,
        true,
    );
    finalize_experiential_section(&mut sections.experiential_gotchas, input.experiential_state);
    finalize_reference_section(
        &mut sections.history,
        ReferenceIndexKind::History,
        input,
        true,
    );
}

pub(super) fn finalize_reference_section<T>(
    section: &mut TaskContextSection<T>,
    kind: ReferenceIndexKind,
    input: &ComposeTaskContextPack,
    applicable: bool,
) {
    if section.budget.omitted_entries > 0 {
        set_budget_limited_state(section);
        return;
    }
    if !applicable {
        section.status = TaskContextSectionStatus::Empty;
        section.status_reason = Some(TaskContextSectionReason::NotApplicable);
        return;
    }
    if input.reference_snapshot.freshness_state == ReferenceFreshnessState::Unavailable
        || input.reference_snapshot.section_states.get(&kind)
            == Some(&ReferenceIndexState::Unavailable)
    {
        section.status = if section.entries.is_empty() {
            TaskContextSectionStatus::Unavailable
        } else {
            TaskContextSectionStatus::Partial
        };
        section.status_reason = Some(TaskContextSectionReason::SourceUnavailable);
        return;
    }
    if input.reference_snapshot.freshness_state == ReferenceFreshnessState::Stale {
        section.status = if section.entries.is_empty() {
            TaskContextSectionStatus::Empty
        } else {
            TaskContextSectionStatus::Partial
        };
        section.status_reason = Some(TaskContextSectionReason::StaleIndex);
        return;
    }
    if input.reference_snapshot.freshness_state == ReferenceFreshnessState::Partial
        || input.reference_snapshot.section_states.get(&kind) == Some(&ReferenceIndexState::Partial)
    {
        section.status = if section.entries.is_empty() {
            TaskContextSectionStatus::Unavailable
        } else {
            TaskContextSectionStatus::Partial
        };
        section.status_reason = Some(TaskContextSectionReason::SourceUnavailable);
        return;
    }
    if section.entries.is_empty() {
        section.status = TaskContextSectionStatus::Empty;
        section.status_reason = Some(TaskContextSectionReason::NoMatches);
    } else {
        section.status = TaskContextSectionStatus::Complete;
        section.status_reason = None;
    }
}

pub(super) fn finalize_experiential_section<T>(
    section: &mut TaskContextSection<T>,
    state: ExperientialRetrievalState,
) {
    if section.budget.omitted_entries > 0 {
        set_budget_limited_state(section);
        return;
    }
    if !section.entries.is_empty() {
        section.status = TaskContextSectionStatus::Complete;
        section.status_reason = None;
        return;
    }
    match state {
        ExperientialRetrievalState::Complete | ExperientialRetrievalState::NoMatches => {
            section.status = TaskContextSectionStatus::Empty;
            section.status_reason = Some(TaskContextSectionReason::NoMatches);
        }
        ExperientialRetrievalState::BelowThreshold => {
            section.status = TaskContextSectionStatus::Empty;
            section.status_reason = Some(TaskContextSectionReason::BelowThreshold);
        }
        ExperientialRetrievalState::Unavailable => {
            section.status = TaskContextSectionStatus::Unavailable;
            section.status_reason = Some(TaskContextSectionReason::SourceUnavailable);
        }
    }
}

pub(super) fn set_budget_limited_state<T>(section: &mut TaskContextSection<T>) {
    section.status = if section.entries.is_empty() {
        TaskContextSectionStatus::Empty
    } else {
        TaskContextSectionStatus::Partial
    };
    section.status_reason = Some(TaskContextSectionReason::BudgetExhausted);
}

pub(super) fn section_allocations(max_tokens: u32) -> TaskContextSectionAllocations {
    let mut values = [
        max_tokens.saturating_mul(10) / 100,
        max_tokens.saturating_mul(25) / 100,
        max_tokens.saturating_mul(15) / 100,
        max_tokens.saturating_mul(15) / 100,
        max_tokens.saturating_mul(10) / 100,
        max_tokens.saturating_mul(15) / 100,
        max_tokens.saturating_mul(10) / 100,
    ];
    let assigned: u32 = values.iter().sum();
    values[1] = values[1].saturating_add(max_tokens.saturating_sub(assigned));
    TaskContextSectionAllocations {
        work_scope: values[0],
        code_anchors: values[1],
        schema: values[2],
        contracts: values[3],
        decisions: values[4],
        experiential_gotchas: values[5],
        history: values[6],
    }
}

pub(super) fn update_used_tokens(sections: &mut TaskContextSections) {
    sections.work_scope.budget.used_tokens = section_used_tokens(&sections.work_scope);
    sections.code_anchors.budget.used_tokens = section_used_tokens(&sections.code_anchors);
    sections.schema.budget.used_tokens = section_used_tokens(&sections.schema);
    sections.contracts.budget.used_tokens = section_used_tokens(&sections.contracts);
    sections.decisions.budget.used_tokens = section_used_tokens(&sections.decisions);
    sections.experiential_gotchas.budget.used_tokens =
        section_used_tokens(&sections.experiential_gotchas);
    sections.history.budget.used_tokens = section_used_tokens(&sections.history);
}

pub(super) fn section_used_tokens<T: BudgetedEntry>(section: &TaskContextSection<T>) -> u32 {
    section
        .entries
        .iter()
        .map(BudgetedEntry::token_estimate)
        .sum()
}

pub(super) fn sections_used_tokens(sections: &TaskContextSections) -> u32 {
    section_used_tokens(&sections.work_scope)
        .saturating_add(section_used_tokens(&sections.code_anchors))
        .saturating_add(section_used_tokens(&sections.schema))
        .saturating_add(section_used_tokens(&sections.contracts))
        .saturating_add(section_used_tokens(&sections.decisions))
        .saturating_add(section_used_tokens(&sections.experiential_gotchas))
        .saturating_add(section_used_tokens(&sections.history))
}

pub(super) fn sections_omitted_entries(sections: &TaskContextSections) -> u32 {
    sections
        .work_scope
        .budget
        .omitted_entries
        .saturating_add(sections.code_anchors.budget.omitted_entries)
        .saturating_add(sections.schema.budget.omitted_entries)
        .saturating_add(sections.contracts.budget.omitted_entries)
        .saturating_add(sections.decisions.budget.omitted_entries)
        .saturating_add(sections.experiential_gotchas.budget.omitted_entries)
        .saturating_add(sections.history.budget.omitted_entries)
}

/// The v1 estimator is approximate, but it must include qualifications and
/// provenance, not only the headline. Prompt renderers enforce their own byte
/// ceiling including the envelope; this does not change the frozen v1 schema.
pub(super) fn account_qualified_entries(sections: &mut TaskContextSections) {
    macro_rules! account {
        ($section:expr) => {
            for entry in &mut $section.entries {
                let value = serde_json::to_string(entry).expect("context entry serializes");
                entry.token_estimate = estimate_tokens(&[&value]);
            }
        };
    }
    account!(sections.work_scope);
    account!(sections.code_anchors);
    account!(sections.schema);
    account!(sections.contracts);
    account!(sections.decisions);
    account!(sections.experiential_gotchas);
    account!(sections.history);
}
