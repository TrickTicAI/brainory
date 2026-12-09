use super::*;
#[test]
fn immutable_run_history_keeps_source_revision_and_typed_origin_separate_from_main() {
    let main = "a".repeat(40);
    let run_revision = "snapshot-run-v3";
    let history = parser::HistoryReferenceRecord {
        source_kind: parser::ReferenceSourceKind::Run,
        source_ref: "metrix:run:synthetic".into(),
        source_revision: run_revision.into(),
        title: "Synthetic run".into(),
        summary: "Observed synthetic fixture result".into(),
        touched_paths: vec!["crates/fixture/lib.rs".into()],
        anchor: parser::ReferenceAnchor::new("crates/fixture/lib.rs", 10, 12),
        metadata: json!({"origin":"metrix","immutable_snapshot":"snapshot-run-v3"}),
    };
    let batch = parser::build_reference_batch(&main, &[], &[], &[history]).unwrap();
    let row = batch.rows().next().unwrap();
    assert_eq!(row.source_kind, parser::ReferenceSourceKind::Run);
    assert_eq!(row.source_revision, run_revision);
    assert_eq!(row.derived_from_commit, main);
    assert!(batch.edges().any(|e| e.edge_kind == "history_touched_path"));
    assert_eq!(batch.status(), parser::ReferenceIndexStatus::Partial);
}
#[test]
fn page_metadata_never_claims_a_missing_section_or_mixes_a_board_commit() {
    let main = "a".repeat(40);
    let board = "b".repeat(40);
    let files = vec![parser::ReferenceSourceFile::new(
        "docs/decisions/001.md",
        "# Fixture decision\n\nSynthetic source.",
    )];
    let mut snapshot = Snapshot {
        identity: Identity {
            repository_id: Uuid::new_v4(),
            repository: "owner/repository".into(),
            main_ref: "refs/heads/main".into(),
            board_ref: "refs/heads/board".into(),
        },
        commits: Commits {
            main: main.clone(),
            board: Some(board),
        },
        batch: parser::build_reference_batch(&main, &files, &[], &[]).unwrap(),
        coverage: vec!["run_history_unavailable".into()],
    };
    snapshot.validate().unwrap();
    let page = git::page_snapshot(&snapshot, 0).unwrap();
    assert_eq!(page["sections"].as_array().unwrap().len(), 7);
    assert!(page["sections"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["kind"] == "board" && s["status"] == "unavailable"));
    assert!(serde_json::to_vec(&page).unwrap().len() < 65536);
    let wrong = snapshot.batch.sections[4].rows[0].clone();
    snapshot.batch.sections[0].rows.push(wrong);
    assert!(snapshot.validate().is_err());
}
