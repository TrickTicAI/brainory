use super::*;
#[tokio::test]
async fn local_owner_scope_and_canonical_exclusions_cannot_be_substituted() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let mut f = fixture().await;
    let o = observation(&f);
    let root = register(&f, o.clone()).await;
    let mut wrong = f.scope.clone();
    wrong.actor_id = Uuid::new_v4();
    assert!(f
        .local
        .admit(
            &wrong,
            &f.fence,
            PathRequest {
                root_id: root,
                path: "/fixture/home/.claude/projects/project/memory/notes.md".into(),
                review: true
            }
        )
        .await
        .is_err());
    for path in [
        "/other/notes.md",
        "/fixture/home/.claude/projects/project/memory/MEMORY.md",
        "/fixture/home/.claude/projects/project/memory/../outside.md",
    ] {
        assert!(f
            .local
            .admit(
                &f.scope,
                &f.fence,
                PathRequest {
                    root_id: root,
                    path: path.into(),
                    review: true
                }
            )
            .await
            .is_err());
    }
    sqlx::query("INSERT INTO memory_local_exclusions(tenant_id,scope_id,repository_id,workspace_id,match_kind,pattern) VALUES($1,$2,$3,$4,'exact','notes.md')")
        .bind(f.scope.tenant_id).bind(f.scope.binding_id).bind(o.repository_id).bind(o.workspace_id).execute(&f.pool).await.unwrap();
    f.fence.policy_epochs[1] += 1;
    assert_eq!(
        f.local
            .admit(
                &f.scope,
                &f.fence,
                PathRequest {
                    root_id: root,
                    path: "/fixture/home/.claude/projects/project/memory/notes.md".into(),
                    review: true
                }
            )
            .await
            .unwrap_err(),
        Error::Denied
    );
    assert_eq!(versions(&f).await, 0);
    let exported = f
        .local
        .export_events(&f.scope, &f.fence, None)
        .await
        .unwrap();
    assert!(exported["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["kind"] == "exclusion" && v["data"]["pattern"] == "notes.md"));
    let mut renamed = o.clone();
    renamed.id = Uuid::new_v4();
    renamed.source_sequence += 1;
    renamed.branch_ref = Some("renamed".into());
    assert_eq!(register(&f, renamed).await, root);
    let replacement = register(&f, observation(&f)).await;
    assert_ne!(root, replacement);
    assert_eq!(
        admitted(&f, replacement, "notes.md", false).await["disposition"],
        "review_required"
    );
}

#[tokio::test]
async fn local_erasure_export_and_reinstall_keep_source_watermarks() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let mut f = fixture().await;
    let o = observation(&f);
    let root = register(&f, o.clone()).await;
    let r = review(
        &f,
        input(
            &f,
            root,
            "notes.md",
            Some(file("Erase this local constraint.")),
            true,
        )
        .await,
        "first",
    )
    .await;
    let page = f.local.export_page(&f.scope, &f.fence, None).await.unwrap();
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    let events = f
        .local
        .export_events(&f.scope, &f.fence, None)
        .await
        .unwrap();
    assert!(events["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["kind"] == "receipt"));
    let p = f
        .local
        .preview_erasure(&f.scope, &f.fence, r.source_id)
        .await
        .unwrap();
    let job = Uuid::new_v4();
    f.local
        .fence_erasure(
            &f.scope,
            &f.fence,
            r.source_id,
            Confirmation {
                preview_id: p.id,
                digest: p.digest,
            },
            job,
            1,
        )
        .await
        .unwrap();
    f.fence.deletion_watermark = 1;
    assert!(!f
        .local
        .verify_absent(&f.scope, &f.fence, job)
        .await
        .unwrap());
    assert!(f.local.erase_batch(&f.scope, &f.fence, job).await.unwrap());
    let retained: Option<Value> =
        sqlx::query_scalar("SELECT payload FROM memory_item_versions WHERE id=$1")
            .bind(&r.item_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(retained.is_none());
    assert_eq!(register(&f, o.clone()).await, root);
    assert!(f
        .local
        .admit(
            &f.scope,
            &f.fence,
            PathRequest {
                root_id: root,
                path: "/fixture/home/.claude/projects/project/memory/notes.md".into(),
                review: true
            }
        )
        .await
        .is_err());
    let mut other_host = o;
    other_host.host_id = Uuid::new_v4();
    let other = register(&f, other_host).await;
    assert!(f
        .local
        .admit(
            &f.scope,
            &f.fence,
            PathRequest {
                root_id: other,
                path: "/fixture/home/.claude/projects/project/memory/notes.md".into(),
                review: true
            }
        )
        .await
        .is_err());
    let page = f.local.export_page(&f.scope, &f.fence, None).await.unwrap();
    assert!(page["items"][0]["path"].is_null());
    assert!(page["items"][0]["fingerprint"].is_null());
    assert!(page["items"][0]["source_mac"].is_string());
    assert_eq!(page["items"][0]["deletion_watermark"], 1);
}
