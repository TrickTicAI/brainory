use super::*;
#[tokio::test]
async fn immutable_objects_cover_repository_routes_schema_contracts_decisions_board_and_history() {
    if skip() {
        return;
    }
    let f = fixture().await;
    let commits = f
        .refs
        .observe(&f.scope, &f.fence, &f.checkout)
        .await
        .unwrap();
    let snapshot = f.checkout.snapshot(&commits, &[]).await.unwrap();
    for kind in parser::ReferenceIndexKind::ALL {
        let section = snapshot
            .batch
            .sections
            .iter()
            .find(|s| s.kind == kind)
            .unwrap();
        assert!(!section.rows.is_empty(), "missing {kind:?}");
    }
    assert!(snapshot.batch.rows().any(|r| r.title.contains("/child")));
    assert!(snapshot
        .batch
        .rows()
        .any(|r| r.source_kind == parser::ReferenceSourceKind::ContractSymbol));
    assert!(snapshot
        .batch
        .rows()
        .filter(|r| r.index_kind == parser::ReferenceIndexKind::Board)
        .all(|r| Some(&r.source_revision) == commits.board.as_ref()));
    let path = f.root.path().join("repo");
    // Dirty checkout bytes never become committed reference evidence.
    write(
        &path,
        "docs/decisions/001-fixture.md",
        "# Uncommitted source must not leak",
    );
    assert_eq!(
        json!(snapshot),
        json!(f.checkout.snapshot(&commits, &[]).await.unwrap())
    );
    git_cmd(&path, &["checkout", "--", "docs/decisions/001-fixture.md"]);
    // Board-only changes must refresh even when main does not advance.
    git_cmd(&path, &["switch", "board"]);
    write(
        &path,
        "orchestration/board/EXR-01.md",
        "---\nid: EXR-01\ntitle: Revised board\nstatus: merged\n---\n",
    );
    git_cmd(&path, &["add", "."]);
    git_cmd(&path, &["commit", "-m", "Board-only change"]);
    let next = f
        .refs
        .observe(&f.scope, &f.fence, &f.checkout)
        .await
        .unwrap();
    assert_eq!(next.main, commits.main);
    assert_ne!(next.board, commits.board);
    let new = f.checkout.snapshot(&next, &[]).await.unwrap();
    assert!(new.batch.rows().any(|r| r.title == "Revised board"));
    git_cmd(&path, &["switch", "main"]);
    write(
        &path,
        "docs/decisions/002-next.md",
        "# ADR 002: Next\n\nA synthetic next revision.",
    );
    git_cmd(&path, &["add", "."]);
    git_cmd(&path, &["commit", "-m", "Next main #43"]);
    let newer = f
        .refs
        .observe(&f.scope, &f.fence, &f.checkout)
        .await
        .unwrap();
    assert_ne!(newer.main, next.main);
    assert_eq!(
        json!(new),
        json!(f.checkout.snapshot(&next, &[]).await.unwrap())
    );
    let mut limited = f.checkout.clone();
    limited.history_limit = 1;
    let s = limited.snapshot(&newer, &[]).await.unwrap();
    assert_eq!(
        s.batch
            .sections
            .iter()
            .find(|s| s.kind == parser::ReferenceIndexKind::History)
            .unwrap()
            .rows
            .len(),
        1
    );
    assert!(s.coverage.contains(&"bounded_git_history".into()));
    git_cmd(&path, &["rm", "docs/decisions/001-fixture.md"]);
    git_cmd(&path, &["commit", "-m", "Delete selected source"]);
    let deleted = f
        .refs
        .observe(&f.scope, &f.fence, &f.checkout)
        .await
        .unwrap();
    let after_delete = f.checkout.snapshot(&deleted, &[]).await.unwrap();
    assert!(!after_delete
        .batch
        .rows()
        .any(|r| r.index_kind == parser::ReferenceIndexKind::Decisions
            && r.anchor.path == "docs/decisions/001-fixture.md"));
    assert_eq!(
        json!(snapshot),
        json!(f.checkout.snapshot(&commits, &[]).await.unwrap())
    );
    let absent = Commits {
        main: newer.main,
        board: None,
    };
    let s = f.checkout.snapshot(&absent, &[]).await.unwrap();
    assert_eq!(
        s.batch
            .sections
            .iter()
            .find(|s| s.kind == parser::ReferenceIndexKind::Board)
            .unwrap()
            .status,
        parser::ReferenceIndexStatus::Unavailable
    );
    f.pool.close().await;
}
#[tokio::test]
async fn repository_boundary_rejects_unsafe_names_paths_retargeting_and_cross_principal_reads() {
    if skip() {
        return;
    }
    let f = fixture().await;
    for bad in ["../repo", "/tmp/repo", "-exec", "repo@{1}", "owner/repo\n"] {
        let mut id = f.checkout.identity().clone();
        id.repository = bad.into();
        assert!(id.validate().is_err());
    }
    for bad in [
        "../outside",
        "/etc/passwd",
        "a/../b",
        "a\\b",
        "a:b",
        "a//b",
        "a\nb",
    ] {
        assert!(!valid_path(bad));
    }
    let r = f.reference();
    let p = Permit {
        reference: &r,
        effect_id: Uuid::new_v4(),
        internal: true,
    };
    let id = f.checkout.identity().clone();
    let mut other = id.clone();
    other.main_ref = "refs/heads/other".into();
    assert!(f.checkout.observe(&p, &other).await.is_err());
    assert!(matches!(
        f.refs.register(&f.scope, &f.fence, other).await,
        Err(Error::Conflict)
    ));
    let mut wrong = r.clone();
    wrong.scope.tenant_id = Uuid::new_v4();
    assert!(f
        .checkout
        .observe(
            &Permit {
                reference: &wrong,
                effect_id: Uuid::new_v4(),
                internal: true
            },
            &id
        )
        .await
        .is_err());
    wrong = r.clone();
    wrong.workspace_id = Some(Uuid::new_v4());
    assert!(f
        .checkout
        .observe(
            &Permit {
                reference: &wrong,
                effect_id: Uuid::new_v4(),
                internal: true
            },
            &id
        )
        .await
        .is_err());
    let commits = f.checkout.observe(&p, &id).await.unwrap();
    assert!(f
        .checkout
        .page(
            &p,
            &id,
            &Commits {
                main: "HEAD:private".into(),
                board: None
            },
            &[],
            0
        )
        .await
        .is_err());
    assert!(f
        .checkout
        .page(&p, &id, &commits, &["../private".into()], 0)
        .await
        .is_err());
    // Submodule/symlink leaves never permit arbitrary filesystem reads.
    let path = f.root.path().join("repo");
    std::os::unix::fs::symlink("/etc/passwd", path.join("docs/decisions/secret.md")).unwrap();
    git_cmd(&path, &["add", "."]);
    git_cmd(&path, &["commit", "-m", "Symlink fixture"]);
    let c = f.checkout.observe(&p, &id).await.unwrap();
    let s = f.checkout.snapshot(&c, &[]).await.unwrap();
    assert!(!s
        .batch
        .rows()
        .any(|r| r.index_kind == parser::ReferenceIndexKind::Decisions
            && r.anchor.path.ends_with("secret.md")));
    assert!(!serde_json::to_string(&s).unwrap().contains("/etc/passwd"));
    assert!(s.coverage.contains(&"unsupported_git_entry".into()));
    std::fs::rename(path.join(".git"), path.join("retained.git")).unwrap();
    std::fs::create_dir(path.join(".git")).unwrap();
    assert!(f.checkout.observe(&p, &id).await.is_err());
    f.pool.close().await;
}
