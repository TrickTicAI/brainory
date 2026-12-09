use super::*;
use crate::memory::ports::Sources;
use memory_protocol::memory::jobs::{Purpose, Reference, SourceRef};

#[tokio::test]
async fn ordinary_agent_cannot_forge_local_owner_trust_and_ingress_is_scoped() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let c = f.local.authorize_ingress(&f.scope, &f.fence).await.unwrap();
    assert!(c.token.starts_with("rsm_"));
    let mut ingress = f.scope.clone();
    ingress.actor_id = c.actor_id;
    ingress.actor_kind = ActorKind::Agent;
    ingress.capabilities = vec!["remember".into(), INGRESS_CAPABILITY.into()];
    let o = observation(&f);
    let root = f
        .local
        .register_attested(
            &ingress,
            &f.fence,
            AttestedRoot {
                observation: o.clone(),
                directory: "/fixture/home/.claude/projects/project/memory".into(),
                workspace_root: "/fixture/repo".into(),
                directory_file_id: "1:2:1000".into(),
                owner_authorized: true,
            },
        )
        .await
        .unwrap();
    let p = PathRequest {
        root_id: root,
        path: "/fixture/home/.claude/projects/project/memory/notes.md".into(),
        review: false,
    };
    assert_eq!(
        f.local.admit(&ingress, &f.fence, p.clone()).await.unwrap()["disposition"],
        "review_required"
    );
    assert_eq!(
        f.local
            .admit(
                &ingress,
                &f.fence,
                PathRequest {
                    review: true,
                    ..p.clone()
                }
            )
            .await
            .unwrap_err(),
        Error::Denied
    );
    let created = review(
        &f,
        input(
            &f,
            root,
            "notes.md",
            Some(file("Owner reviewed this exact local source.")),
            true,
        )
        .await,
        "owner",
    )
    .await;
    let ad = f.local.admit(&ingress, &f.fence, p.clone()).await.unwrap();
    let body = Input {
        admission_id: ad["admission_id"].as_str().unwrap().parse().unwrap(),
        file: Some(file("A fresh authorized local edit.")),
        include_user: false,
        dedupe: None,
    };
    assert_eq!(
        f.local
            .apply(&ingress, &f.fence, "native", body, None)
            .await
            .unwrap()
            .disposition,
        "corrected"
    );
    let mut ordinary = ingress.clone();
    ordinary.actor_id = Uuid::new_v4();
    ordinary.capabilities = vec!["remember".into()];
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at,token_hash) VALUES($1,$2,$3,'agent',$4,$5,$6,false,now()+interval '1 hour','fixture-ordinary-agent-hash')")
        .bind(Uuid::new_v4()).bind(ordinary.binding_id).bind(ordinary.actor_id).bind(Uuid::new_v4()).bind(&ordinary.capabilities).bind(&ordinary.sensitivities).execute(&f.pool).await.unwrap();
    assert_eq!(
        f.local
            .admit(&ordinary, &f.fence, p.clone())
            .await
            .unwrap_err(),
        Error::Denied
    );
    ordinary.capabilities.push(INGRESS_CAPABILITY.into());
    assert_eq!(
        f.local
            .admit(&ordinary, &f.fence, p.clone())
            .await
            .unwrap_err(),
        Error::Conflict
    );
    let other = f.local.authorize_ingress(&f.scope, &f.fence).await.unwrap();
    let mut different = ingress.clone();
    different.actor_id = other.actor_id;
    assert_eq!(
        f.local
            .admit(&different, &f.fence, p.clone())
            .await
            .unwrap_err(),
        Error::NotFound
    );
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=now() WHERE id=$1")
        .bind(c.credential_id)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(f.local.admit(&ingress, &f.fence, p).await.is_err());
    assert_ne!(created.item_id, None);
}

#[tokio::test]
async fn source_port_and_paged_receipts_preserve_exact_workspace_and_deletion() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let o = observation(&f);
    let root = register(&f, o.clone()).await;
    let r = review(
        &f,
        input(&f, root, "notes.md", Some(file("Scoped source.")), true).await,
        "first",
    )
    .await;
    let ids: (Uuid, Uuid) =
        sqlx::query_as("SELECT lineage,incarnation FROM memory_local_sources WHERE id=$1")
            .bind(r.source_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let source = SourceRef {
        family: "local_sync".into(),
        id: r.source_id.to_string(),
        revision: 1,
        lineage: ids.0,
        incarnation: ids.1,
    };
    let reference = Reference {
        scope: f.scope.clone(),
        fence: f.fence.clone(),
        egress_revision: 0,
        workspace_id: Some(o.workspace_id),
        observation_id: Some(o.id),
        purpose: Purpose::Learning,
        sources: vec![source.clone()],
    };
    let mut tx = f.pool.begin().await.unwrap();
    family::LocalSources
        .validate(&mut tx, &reference, &source)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    let mut wrong = reference.clone();
    wrong.workspace_id = Some(Uuid::new_v4());
    let mut tx = f.pool.begin().await.unwrap();
    assert!(family::LocalSources
        .validate(&mut tx, &wrong, &source)
        .await
        .is_err());
    tx.rollback().await.unwrap();
    // Equal source revisions still have distinct event sequences and paginate.
    for i in 0..102 {
        let body = input(&f, root, "notes.md", Some(file("Scoped source.")), false).await;
        f.local
            .apply(&f.scope, &f.fence, &format!("unchanged-{i}"), body, None)
            .await
            .unwrap();
    }
    let first = f
        .local
        .export_effects(&f.scope, &f.fence, r.source_id, 0)
        .await
        .unwrap();
    assert_eq!(first["items"].as_array().unwrap().len(), 100);
    let last = f
        .local
        .export_effects(
            &f.scope,
            &f.fence,
            r.source_id,
            first["next_after"].as_i64().unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(last["items"].as_array().unwrap().len(), 3);
    let events = f
        .local
        .export_events(&f.scope, &f.fence, None)
        .await
        .unwrap();
    assert_eq!(events["items"].as_array().unwrap().len(), 100);
    assert!(events["next_after"].is_string());
    f.local
        .apply(
            &f.scope,
            &f.fence,
            "delete",
            input(&f, root, "notes.md", None, false).await,
            None,
        )
        .await
        .unwrap();
    let mut tx = f.pool.begin().await.unwrap();
    assert!(family::LocalSources
        .validate(&mut tx, &reference, &source)
        .await
        .is_err());
    tx.rollback().await.unwrap();
}
