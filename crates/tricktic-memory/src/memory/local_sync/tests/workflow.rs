use super::*;
#[tokio::test]
async fn local_create_correct_unchanged_delete_and_rename_preserve_history() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let root = register(&f, observation(&f)).await;
    assert_eq!(
        admitted(&f, root, "notes.md", false).await["disposition"],
        "review_required"
    );
    let first = review(
        &f,
        input(
            &f,
            root,
            "notes.md",
            Some(file("Initial owner constraint.")),
            true,
        )
        .await,
        "create",
    )
    .await;
    assert_eq!(first.disposition, "created");
    let same = input(
        &f,
        root,
        "notes.md",
        Some(file("Initial owner constraint.")),
        false,
    )
    .await;
    assert_eq!(
        f.local
            .apply(&f.scope, &f.fence, "same", same.clone(), None)
            .await
            .unwrap()
            .disposition,
        "unchanged"
    );
    assert_eq!(versions(&f).await, 1);
    let replay = f
        .local
        .apply(&f.scope, &f.fence, "same", same, None)
        .await
        .unwrap();
    assert!(replay.replayed);
    let corrected = f
        .local
        .apply(
            &f.scope,
            &f.fence,
            "correct",
            input(
                &f,
                root,
                "notes.md",
                Some(file("Updated owner constraint.")),
                false,
            )
            .await,
            None,
        )
        .await
        .unwrap();
    assert_eq!(corrected.disposition, "corrected");
    assert_ne!(corrected.item_id, first.item_id);
    let old: Value = sqlx::query_scalar("SELECT payload FROM memory_item_versions WHERE id=$1")
        .bind(&first.item_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(old["content"], "Initial owner constraint.");
    let new: Value = sqlx::query_scalar("SELECT payload FROM memory_item_versions WHERE id=$1")
        .bind(&corrected.item_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(new["predecessor_id"], json!(first.item_id));
    assert_eq!(new["trust_tier"], "owner");
    let renamed = review(
        &f,
        input(
            &f,
            root,
            "renamed.md",
            Some(file("Updated owner constraint.")),
            true,
        )
        .await,
        "rename",
    )
    .await;
    assert_ne!(renamed.source_id, first.source_id);
    let deleted = f
        .local
        .apply(
            &f.scope,
            &f.fence,
            "delete",
            input(&f, root, "notes.md", None, false).await,
            None,
        )
        .await
        .unwrap();
    assert_eq!(deleted.disposition, "archived");
    let active: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_item_versions WHERE is_latest AND status='active'",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(active, 1);
}

#[tokio::test]
async fn local_preview_changed_content_secret_and_user_opt_in_are_guarded() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let root = register(&f, observation(&f)).await;
    let mut body = input(&f, root, "notes.md", Some(file("Reviewed content.")), true).await;
    let p = f
        .local
        .preview(&f.scope, &f.fence, body.clone())
        .await
        .unwrap();
    body.file = Some(file("Changed since preview."));
    assert_eq!(
        f.local
            .apply(
                &f.scope,
                &f.fence,
                "changed",
                body,
                Some(Confirmation {
                    preview_id: p.id,
                    digest: p.digest
                })
            )
            .await
            .unwrap_err(),
        Error::Conflict
    );
    let unsafe_input = input(
        &f,
        root,
        "secret.md",
        Some(file(&format!(
            "safe start ghp_{}",
            "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789"
        ))),
        true,
    )
    .await;
    assert_eq!(
        f.local
            .preview(&f.scope, &f.fence, unsafe_input)
            .await
            .unwrap_err(),
        Error::Invalid
    );
    let mut user = file("Personal preference.");
    user.memory_type = "user".into();
    let mut body = input(&f, root, "user.md", Some(user), true).await;
    assert_eq!(
        f.local
            .preview(&f.scope, &f.fence, body.clone())
            .await
            .unwrap_err(),
        Error::Denied
    );
    body.include_user = true;
    review(&f, body, "user-opt-in").await;
    assert_eq!(versions(&f).await, 1);
    let mut user = file("Revised preference.");
    user.memory_type = "user".into();
    let body = input(&f, root, "user.md", Some(user), false).await;
    assert_eq!(
        f.local
            .apply(&f.scope, &f.fence, "user-update", body, None)
            .await
            .unwrap()
            .disposition,
        "corrected"
    );
}

#[tokio::test]
async fn local_pause_off_resume_and_uncertain_scan_require_fresh_owner_preview() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let mut f = fixture().await;
    let root = register(&f, observation(&f)).await;
    review(
        &f,
        input(&f, root, "notes.md", Some(file("Before pause.")), true).await,
        "first",
    )
    .await;
    let queued = input(
        &f,
        root,
        "notes.md",
        Some(file("Queued before pause.")),
        false,
    )
    .await;
    for mode in ["read_only", "off", "learn"] {
        f.fence.policy_epochs[0] += 1;
        f.fence.mode = match mode {
            "off" => Mode::Off,
            "learn" => Mode::Learn,
            _ => Mode::ReadOnly,
        };
        f.fence.paused = mode == "read_only";
        sqlx::query("UPDATE memory_item_store_state SET mode=$2,paused=$3,policy_epochs=$4 WHERE binding_id=$1").bind(f.scope.binding_id).bind(mode).bind(f.fence.paused).bind(&f.fence.policy_epochs).execute(&f.pool).await.unwrap();
        assert_eq!(
            admitted(&f, root, "notes.md", false).await["disposition"],
            if mode == "learn" {
                "review_required"
            } else {
                "policy_denied"
            }
        );
    }
    assert!(f
        .local
        .apply(&f.scope, &f.fence, "old-queued", queued, None)
        .await
        .is_err());
    assert_eq!(
        admitted(&f, root, "new-paused-file.md", false).await["disposition"],
        "review_required"
    );
    assert_eq!(
        admitted(&f, root, "deleted-while-paused.md", false).await["disposition"],
        "review_required"
    );
    assert_eq!(versions(&f).await, 1);
    let r = review(
        &f,
        input(
            &f,
            root,
            "notes.md",
            Some(file("Changed while paused.")),
            true,
        )
        .await,
        "deliberate-resync",
    )
    .await;
    assert_eq!(r.disposition, "corrected");
    sqlx::query("UPDATE memory_local_roots SET last_seen=now()-interval '61 seconds' WHERE id=$1")
        .bind(root)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        admitted(&f, root, "notes.md", false).await["disposition"],
        "review_required"
    );
    assert_eq!(versions(&f).await, 2);
    assert_eq!(
        review(
            &f,
            input(&f, root, "notes.md", None, true).await,
            "review-deletion"
        )
        .await
        .disposition,
        "archived"
    );
}
