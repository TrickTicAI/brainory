use super::*;
pub fn index_decisions(commit: &str, files: &[ReferenceSourceFile]) -> IndexResult {
    validate_commit(commit)?;
    let docs = files
        .iter()
        .filter(|file| {
            ((file.path.starts_with("docs/adrs/") || file.path.starts_with("docs/decisions/"))
                || file.path == "docs/06-decision-ledger.md"
                || file.path == "docs/README.md")
                && file.path.ends_with(".md")
        })
        .collect::<Vec<_>>();
    if docs.is_empty() {
        return Err(ReferenceIndexError(
            "canonical decision documents are unavailable".to_string(),
        ));
    }
    let mut rows = Vec::new();
    for file in docs {
        let heading = file
            .content
            .lines()
            .find(|line| line.trim_start().starts_with("# "))
            .map(|line| line.trim_start_matches('#').trim())
            .unwrap_or(&file.path);
        let status = file
            .content
            .lines()
            .find_map(|line| {
                let trimmed = line.trim().trim_start_matches('-').trim();
                trimmed
                    .strip_prefix("Status:")
                    .or_else(|| trimmed.strip_prefix("**Status:**"))
                    .map(str::trim)
            })
            .unwrap_or("current");
        let summary = first_prose_paragraph(&file.content).unwrap_or_else(|| heading.to_string());
        let source_kind =
            if file.path.starts_with("docs/adrs/") || file.path.starts_with("docs/decisions/") {
                ReferenceSourceKind::Decision
            } else {
                ReferenceSourceKind::Document
            };
        let source_ref = if source_kind == ReferenceSourceKind::Decision {
            heading
                .split(':')
                .next()
                .unwrap_or(heading)
                .trim()
                .to_string()
        } else {
            file.path.clone()
        };
        let line = line_of(&file.content, heading).unwrap_or(1);
        rows.push(make_row(
            ReferenceIndexKind::Decisions,
            source_kind,
            RowProvenance::new(
                &source_ref,
                commit,
                commit,
                ReferenceAnchor::new(&file.path, line, line),
            ),
            heading,
            &one_line(&summary, 500),
            json!({"status": status, "document_path": file.path}),
        ));
    }
    Ok((rows, Vec::new()))
}

pub fn index_board_records(
    commit: &str,
    files: &[ReferenceSourceFile],
    provided: &[BoardReferenceRecord],
) -> IndexResult {
    validate_commit(commit)?;
    let mut records = provided
        .iter()
        .cloned()
        .map(normalize_board_record)
        .collect::<Vec<_>>();
    let provided_ids = records
        .iter()
        .map(|record| record.unit_id.clone())
        .collect::<BTreeSet<_>>();
    for file in files
        .iter()
        .filter(|file| file.path.starts_with("orchestration/board/") && file.path.ends_with(".md"))
    {
        if let Some(record) = board_record_from_markdown(file, commit) {
            if !provided_ids.contains(&record.unit_id) {
                records.push(record);
            }
        }
    }
    if records.is_empty() {
        return Err(ReferenceIndexError(
            "canonical orchestration board records are unavailable".to_string(),
        ));
    }
    records.sort_by(|left, right| left.unit_id.cmp(&right.unit_id));
    let mut rows = Vec::new();
    let mut edges = Vec::new();
    for record in records {
        let source_ref = format!("board_unit:{}", record.unit_id);
        rows.push(make_row(
            ReferenceIndexKind::Board,
            ReferenceSourceKind::BoardUnit,
            RowProvenance::new(
                &source_ref,
                &record.source_revision,
                commit,
                record.anchor.clone(),
            ),
            &record.title,
            &format!("{} is {}.", record.unit_id, record.status),
            json!({
                "unit_id": record.unit_id,
                "status": record.status,
                "owned_paths": record.owned_paths,
                "forbidden_paths": record.forbidden_paths,
                "depends_on": record.depends_on,
                "history": record.history,
                "board_metadata": record.metadata,
                "indexed_with_commit": commit,
            }),
        ));
        for path in &record.owned_paths {
            edges.push(make_edge(
                ReferenceIndexKind::Board,
                "board_owns_path",
                &source_ref,
                &format!("path:{path}"),
                commit,
                record.anchor.clone(),
                json!({}),
            ));
        }
        for path in &record.forbidden_paths {
            edges.push(make_edge(
                ReferenceIndexKind::Board,
                "board_forbids_path",
                &source_ref,
                &format!("path:{path}"),
                commit,
                record.anchor.clone(),
                json!({}),
            ));
        }
        for dependency in &record.depends_on {
            edges.push(make_edge(
                ReferenceIndexKind::Board,
                "board_depends_on",
                &source_ref,
                &format!("board_unit:{dependency}"),
                commit,
                record.anchor.clone(),
                json!({}),
            ));
        }
    }
    Ok((rows, edges))
}

pub(super) fn normalize_board_record(mut record: BoardReferenceRecord) -> BoardReferenceRecord {
    record.owned_paths = normalize_paths(record.owned_paths);
    record.forbidden_paths = normalize_paths(record.forbidden_paths);
    record.depends_on.sort();
    record.depends_on.dedup();
    record
}

pub(super) fn board_record_from_markdown(
    file: &ReferenceSourceFile,
    commit: &str,
) -> Option<BoardReferenceRecord> {
    let frontmatter = markdown_frontmatter(&file.content)?;
    let unit_id = frontmatter.get("id")?.trim_matches('"').to_string();
    let title = frontmatter
        .get("title")
        .map(|value| value.trim_matches('"').to_string())
        .unwrap_or_else(|| unit_id.clone());
    let status = frontmatter
        .get("status")
        .map(|value| value.trim_matches('"').to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let depends_on = frontmatter
        .get("depends_on")
        .map(|value| parse_inline_array(value))
        .unwrap_or_default();
    let owned_paths = markdown_bullets_under(&file.content, "## Owns these paths");
    let forbidden_paths = markdown_bullets_under(&file.content, "## Must NOT touch");
    let history = yaml_list_under(&file.content, "history:");
    let line = line_of(&file.content, &format!("id: {unit_id}"))
        .or_else(|| line_of(&file.content, &unit_id))
        .unwrap_or(1);
    Some(normalize_board_record(BoardReferenceRecord {
        unit_id,
        title,
        status,
        owned_paths,
        forbidden_paths,
        depends_on,
        history,
        source_revision: commit.to_string(),
        anchor: ReferenceAnchor::new(&file.path, line, line),
        metadata: json!({"source": "git_board_markdown"}),
    }))
}

pub(super) fn board_record_from_row(row: &ReferenceRow) -> Option<BoardReferenceRecord> {
    let unit_id = row.metadata.get("unit_id")?.as_str()?.to_string();
    Some(BoardReferenceRecord {
        unit_id,
        title: row.title.clone(),
        status: row
            .metadata
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string(),
        owned_paths: json_strings(row.metadata.get("owned_paths")),
        forbidden_paths: json_strings(row.metadata.get("forbidden_paths")),
        depends_on: json_strings(row.metadata.get("depends_on")),
        history: json_strings(row.metadata.get("history")),
        source_revision: row.source_revision.clone(),
        anchor: row.anchor.clone(),
        metadata: row
            .metadata
            .get("board_metadata")
            .cloned()
            .unwrap_or_else(|| json!({})),
    })
}

pub fn index_history_records(commit: &str, records: &[HistoryReferenceRecord]) -> IndexResult {
    validate_commit(commit)?;
    let mut rows = Vec::new();
    let mut edges = Vec::new();
    let mut records = records.to_vec();
    records.sort_by(|left, right| {
        left.source_kind
            .cmp(&right.source_kind)
            .then(left.source_ref.cmp(&right.source_ref))
    });
    for record in records {
        if !matches!(
            record.source_kind,
            ReferenceSourceKind::PullRequest | ReferenceSourceKind::Run
        ) {
            continue;
        }
        let touched_paths = normalize_paths(record.touched_paths);
        let mut metadata = record.metadata;
        if let Some(object) = metadata.as_object_mut() {
            object.insert("touched_paths".to_string(), json!(&touched_paths));
        } else {
            metadata = json!({"touched_paths": touched_paths});
        }
        rows.push(make_row(
            ReferenceIndexKind::History,
            record.source_kind,
            RowProvenance::new(
                &record.source_ref,
                &record.source_revision,
                commit,
                record.anchor.clone(),
            ),
            &record.title,
            &one_line(&record.summary, 500),
            metadata,
        ));
        for path in touched_paths {
            edges.push(make_edge(
                ReferenceIndexKind::History,
                "history_touched_path",
                &record.source_ref,
                &format!("path:{path}"),
                commit,
                record.anchor.clone(),
                json!({}),
            ));
        }
    }
    Ok((rows, edges))
}
