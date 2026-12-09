use super::*;
use crate::memory::providers::registry::throwaway;
use std::os::unix::fs::PermissionsExt;

async fn rows(pool: &PgPool, table: &str) -> Vec<String> {
    sqlx::query_scalar(&format!(
        "SELECT row_to_json(t)::text FROM {table} t ORDER BY row_to_json(t)::text"
    ))
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn throwaway_copies_only_models_reseals_keys_and_preserves_source() {
    let source = Fixture::new().await;
    source.policies(true).await;
    let credential = Uuid::new_v4();
    let sealed = source
        .service
        .custody
        .seal_account(
            source.scope.tenant_id,
            "fixture",
            credential,
            7,
            b"invented-test-key",
        )
        .unwrap();
    sqlx::query("INSERT INTO memory_provider_account_credentials(id,tenant_id,provider,revision,sealed) VALUES($1,$2,'fixture',7,$3)")
        .bind(credential).bind(source.scope.tenant_id).bind(&sealed).execute(&source.pool).await.unwrap();
    for s in Surface::ALL
        .into_iter()
        .filter(|s| *s != Surface::LearnedRerank)
    {
        let mut assignment = source.assignment();
        if let Assignment::Model { selection: m } = &mut assignment {
            m.capability = capability(s);
            if matches!(
                s,
                Surface::UsefulnessJudge
                    | Surface::DistillQualityJudge
                    | Surface::PromotionAuditJudge
            ) {
                m.model = "fixture-judge".into();
            }
        }
        let value = serde_json::to_value(assignment).unwrap();
        sqlx::query("INSERT INTO memory_provider_assignments(binding_id,surface,active,active_health,active_revision,draft) VALUES($1,$2,$3,'ready',3,'{\"state\":\"unconfigured\"}')")
            .bind(source.scope.binding_id).bind(s.key()).bind(&value).execute(&source.pool).await.unwrap();
        sqlx::query("INSERT INTO memory_account_model_defaults(account_id,surface,revision,assignment,source_binding_id) VALUES($1,$2,3,$3,$4)")
            .bind(source.scope.tenant_id).bind(s.key()).bind(value).bind(source.scope.binding_id).execute(&source.pool).await.unwrap();
    }
    // A real source row outside the copy allowlist, not merely empty tables.
    sqlx::query("INSERT INTO memory_item_versions(tenant_id,binding_id,id,lineage_id,revision,recorded_from,created_at,is_latest,status,sensitivity,applicability_key) VALUES($1,$2,'mem_invented_private_history',$3,1,now(),now(),true,'deleted','internal',$4)")
        .bind(source.scope.tenant_id).bind(source.scope.binding_id).bind(Uuid::new_v4()).bind(Uuid::new_v4()).execute(&source.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_provider_usage(id,tenant_id,binding_id,actor_id,surface,assignment_revision,assignment,state,purpose,requests_reserved,reserved_microusd,expires_at,lineages,incarnations) VALUES($1,$2,$3,$4,'memory.distill',1,'{}','succeeded','learning',1,0,now(),'{}','{}')")
        .bind(Uuid::new_v4()).bind(source.scope.tenant_id).bind(source.scope.binding_id).bind(source.scope.actor_id).execute(&source.pool).await.unwrap();
    // Snapshot every public table, including identities/grants and policies.
    // Synthetic-only data; comparisons never print row contents.
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT tablename FROM pg_tables WHERE schemaname='public' ORDER BY tablename",
    )
    .fetch_all(&source.pool)
    .await
    .unwrap();
    let mut before = Vec::new();
    for table in &tables {
        before.push(rows(&source.pool, table).await);
    }
    let snapshot = throwaway::read(
        &source.pool,
        source.scope.tenant_id,
        source.scope.binding_id,
        false,
    )
    .await
    .unwrap();
    let mut target = Fixture::new().await;
    let mut target_before = Vec::new();
    for table in &tables {
        target_before.push(rows(&target.pool, table).await);
    }
    let path = std::env::temp_dir().join(format!("throwaway-key-{}", Uuid::new_v4()));
    std::fs::write(&path, [23; 32]).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    target.service.custody = Arc::new(Custody::load(&path).unwrap());
    std::fs::remove_file(path).unwrap();
    let notices = target
        .service
        .import_throwaway(
            snapshot,
            &source.service.custody,
            target.scope.tenant_id,
            target.scope.binding_id,
            10,
        )
        .await
        .unwrap();
    assert!(notices.is_empty());
    let generated = [
        "memory_provider_account_credentials",
        "memory_provider_assignments",
        "memory_account_model_defaults",
        "memory_provider_policies",
        "memory_job_egress",
        "memory_embedding_spaces",
        "memory_embedding_reads",
        "memory_retrieval_config",
    ];
    for (i, table) in tables.iter().enumerate() {
        if table == "memory_item_store_state" {
            // Assignment triggers advance only the target's cache revision.
            let after = rows(&target.pool, table).await;
            assert_eq!(target_before[i].len(), after.len());
            for (before, after) in target_before[i].iter().zip(after.iter()) {
                let mut before: Value = serde_json::from_str(before).unwrap();
                let mut after: Value = serde_json::from_str(after).unwrap();
                if before["binding_id"] == target.scope.binding_id.to_string() {
                    assert!(
                        after["snapshot_revision"].as_i64() > before["snapshot_revision"].as_i64()
                    );
                } else {
                    assert_eq!(before["snapshot_revision"], after["snapshot_revision"]);
                }
                before.as_object_mut().unwrap().remove("snapshot_revision");
                after.as_object_mut().unwrap().remove("snapshot_revision");
                assert!(
                    before == after,
                    "target state changed beyond cache revision"
                );
            }
            continue;
        }
        if !generated.contains(&table.as_str()) {
            assert!(
                target_before[i] == rows(&target.pool, table).await,
                "unexpected target table changed: {table}"
            );
        }
    }
    for (i, table) in tables.iter().enumerate() {
        assert!(
            before[i] == rows(&source.pool, table).await,
            "source changed: {table}"
        );
    }
    let (new_id, new_sealed): (Uuid, Vec<u8>) =
        sqlx::query_as("SELECT id,sealed FROM memory_provider_account_credentials")
            .fetch_one(&target.pool)
            .await
            .unwrap();
    assert_ne!(new_id, credential);
    assert!(new_sealed != sealed);
    assert!(source
        .service
        .custody
        .open_account(target.scope.tenant_id, "fixture", new_id, 1, &new_sealed)
        .is_err());
    let plain = target
        .service
        .custody
        .open_account(target.scope.tenant_id, "fixture", new_id, 1, &new_sealed)
        .unwrap();
    assert!(plain.0 == b"invented-test-key");
    for table in [
        "memory_item_versions",
        "memory_provider_usage",
        "memory_provider_history",
        "memory_host_credentials",
    ] {
        assert!(
            rows(&target.pool, table).await.is_empty(),
            "unexpected copied rows: {table}"
        );
    }
    let drafts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_provider_assignments WHERE draft IS NOT NULL",
    )
    .fetch_one(&target.pool)
    .await
    .unwrap();
    assert_eq!(drafts, 0);
    let policies: Vec<Value> = sqlx::query_scalar("SELECT policy FROM memory_provider_policies")
        .fetch_all(&target.pool)
        .await
        .unwrap();
    assert_eq!(policies.len(), 2);
    assert!(policies
        .iter()
        .all(|p| p["limits"]["requests_per_hour"] == 10));
    // Models are immediately ready for actual admission, without a browser test.
    for s in Surface::ALL
        .into_iter()
        .filter(|s| *s != Surface::LearnedRerank)
    {
        assert!(
            target
                .service
                .bind_model(&target.scope, &target.fence, s)
                .await
                .is_ok(),
            "{}",
            s.key()
        );
    }
    let again = throwaway::read(
        &source.pool,
        source.scope.tenant_id,
        source.scope.binding_id,
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        target
            .service
            .import_throwaway(
                again,
                &source.service.custody,
                target.scope.tenant_id,
                target.scope.binding_id,
                10
            )
            .await,
        Err(Error::Conflict)
    );
}

#[tokio::test]
async fn throwaway_subscription_assignments_are_unassigned_without_opening_login() {
    let source = Fixture::new().await;
    let mut assignment = source.assignment();
    if let Assignment::Model { selection } = &mut assignment {
        selection.provider = "claude-subscription".into();
        selection.capability = Capability::StructuredGeneration;
    }
    sqlx::query("INSERT INTO memory_provider_assignments(binding_id,surface,active) VALUES($1,'memory.distill',$2)")
        .bind(source.scope.binding_id).bind(serde_json::to_value(assignment).unwrap()).execute(&source.pool).await.unwrap();
    // Invalid ciphertext proves subscription material is never opened or transferred.
    sqlx::query("INSERT INTO memory_provider_account_credentials(id,tenant_id,provider,sealed) VALUES($1,$2,'claude-subscription',$3)")
        .bind(Uuid::new_v4()).bind(source.scope.tenant_id).bind(vec![1u8]).execute(&source.pool).await.unwrap();
    let snapshot = throwaway::read(
        &source.pool,
        source.scope.tenant_id,
        source.scope.binding_id,
        false,
    )
    .await
    .unwrap();
    let target = Fixture::new().await;
    let notices = target
        .service
        .import_throwaway(
            snapshot,
            &source.service.custody,
            target.scope.tenant_id,
            target.scope.binding_id,
            5,
        )
        .await
        .unwrap();
    assert_eq!(notices,vec!["Writer left unassigned: its subscription sign-in belongs to the source install and is not copied."]);
    assert!(rows(&target.pool, "memory_provider_account_credentials")
        .await
        .is_empty());
    let active: Value = sqlx::query_scalar(
        "SELECT active FROM memory_provider_assignments WHERE surface='memory.distill'",
    )
    .fetch_one(&target.pool)
    .await
    .unwrap();
    assert_eq!(active, json!({"state":"unconfigured"}));
}

/// A target whose worker offers the Claude subscription, with its own custody key.
async fn claude_target() -> Fixture {
    use crate::memory::providers::generation::{ClaudeSubscription, SUBSCRIPTION_PROVIDER};
    let mut target = Fixture::new().await;
    let path = std::env::temp_dir().join(format!("throwaway-key-{}", Uuid::new_v4()));
    std::fs::write(&path, [41; 32]).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let custody = Arc::new(Custody::load(&path).unwrap());
    std::fs::remove_file(path).unwrap();
    // The CLI is never started: importing assigns and seals, nothing more.
    let adapter = ClaudeSubscription::new("/nonexistent/claude".into(), "/nonexistent".into());
    let adapters: BTreeMap<String, Arc<dyn adapters::Adapter>> = BTreeMap::from([(
        SUBSCRIPTION_PROVIDER.into(),
        Arc::new(adapter.unwrap()) as _,
    )]);
    target.service = Providers::new(
        target.pool.clone(),
        AuthoritySelection::OwnedFixture,
        custody,
        adapters,
    );
    target
}
async fn active(pool: &PgPool, surface: &str) -> Value {
    sqlx::query_scalar("SELECT active FROM memory_provider_assignments WHERE surface=$1")
        .bind(surface)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn throwaway_copies_the_claude_login_resealed_only_when_authorized() {
    use crate::memory::providers::generation::subscription_model;
    let source = Fixture::new().await;
    let login = b"sk-ant-oat01-synthetic-throwaway-test-0001";
    let credential = Uuid::new_v4();
    let sealed = source
        .service
        .custody
        .seal_account(
            source.scope.tenant_id,
            "claude-subscription",
            credential,
            1,
            login,
        )
        .unwrap();
    sqlx::query("INSERT INTO memory_provider_account_credentials(id,tenant_id,provider,sealed) VALUES($1,$2,'claude-subscription',$3)")
        .bind(credential).bind(source.scope.tenant_id).bind(&sealed).execute(&source.pool).await.unwrap();
    // Invalid ciphertext proves the self-renewing Codex login is never opened.
    sqlx::query("INSERT INTO memory_provider_account_credentials(id,tenant_id,provider,sealed) VALUES($1,$2,'codex-subscription',$3)")
        .bind(Uuid::new_v4()).bind(source.scope.tenant_id).bind(vec![1u8]).execute(&source.pool).await.unwrap();
    for (surface, model) in [
        ("memory.distill", "claude-haiku-4-5-20251001"),
        ("memory.distill_quality_judge", "claude-sonnet-5-5"),
    ] {
        let assignment = Assignment::Model {
            selection: Box::new(subscription_model(model).unwrap()),
        };
        sqlx::query(
            "INSERT INTO memory_provider_assignments(binding_id,surface,active) VALUES($1,$2,$3)",
        )
        .bind(source.scope.binding_id)
        .bind(surface)
        .bind(serde_json::to_value(assignment).unwrap())
        .execute(&source.pool)
        .await
        .unwrap();
    }
    let before = rows(&source.pool, "memory_provider_account_credentials").await;
    let snapshot = throwaway::read(
        &source.pool,
        source.scope.tenant_id,
        source.scope.binding_id,
        true,
    )
    .await
    .unwrap();
    let target = claude_target().await;
    let notices = target
        .service
        .import_throwaway(
            snapshot,
            &source.service.custody,
            target.scope.tenant_id,
            target.scope.binding_id,
            40,
        )
        .await
        .unwrap();
    assert!(notices.contains(
        &"Claude subscription login copied for this install only; it is removed with it."
            .to_owned()
    ));
    assert!(!notices.iter().any(|n| n.starts_with("Writer left")));
    // The source login is as it was: not renewed, replaced or revoked.
    assert!(before == rows(&source.pool, "memory_provider_account_credentials").await);
    let (provider, new_id, new_sealed): (String, Uuid, Vec<u8>) =
        sqlx::query_as("SELECT provider,id,sealed FROM memory_provider_account_credentials")
            .fetch_one(&target.pool)
            .await
            .unwrap();
    assert_eq!(provider, "claude-subscription");
    assert!(new_id != credential && new_sealed != sealed);
    let open = |custody: &Custody| {
        custody.open_account(
            target.scope.tenant_id,
            "claude-subscription",
            new_id,
            1,
            &new_sealed,
        )
    };
    assert!(open(&source.service.custody).is_err());
    assert!(open(&target.service.custody).unwrap().0 == login);
    let writer = active(&target.pool, "memory.distill").await;
    assert_eq!(writer["selection"]["provider"], "claude-subscription");
    assert_eq!(writer["selection"]["model"], "claude-haiku-4-5-20251001");
    assert!(writer["selection"]["credential"].is_null());
    assert_eq!(
        active(&target.pool, "memory.distill_quality_judge").await["selection"]["model"],
        "claude-sonnet-5-5"
    );
    // A CLI call gets the adapter's full time; the request cap is the run's.
    let policies: Vec<Value> = sqlx::query_scalar("SELECT policy FROM memory_provider_policies")
        .fetch_all(&target.pool)
        .await
        .unwrap();
    assert!(policies.iter().all(|p| p["limits"]["timeout_ms"] == 180_000
        && p["limits"]["requests_per_hour"] == 40
        && p["limits"]["max_attempts"] == 1));
}

#[tokio::test]
async fn invented_login_assigns_writer_and_judge_without_reading_an_install() {
    let target = claude_target().await;
    let (tenant, binding) = (target.scope.tenant_id, target.scope.binding_id);
    assert_eq!(
        target
            .service
            .import_invented("not-offered", "claude-sonnet-5-5", tenant, binding, 20)
            .await,
        Err(Error::Invalid)
    );
    let notices = target
        .service
        .import_invented(
            "claude-haiku-4-5-20251001",
            "claude-sonnet-5-5",
            tenant,
            binding,
            20,
        )
        .await
        .unwrap();
    assert!(notices.contains(
        &"Writer and Judge use an invented login: only a stand-in CLI answers.".to_owned()
    ));
    assert_eq!(
        active(&target.pool, "memory.distill").await["selection"]["model"],
        "claude-haiku-4-5-20251001"
    );
    for surface in ["memory.distill_quality_judge", "memory.usefulness_judge"] {
        assert_eq!(
            active(&target.pool, surface).await["selection"]["model"],
            "claude-sonnet-5-5",
            "{surface}"
        );
    }
    // No Search model: nothing but the two named roles reaches a provider.
    assert_ne!(
        active(&target.pool, "memory.embedding").await["state"],
        "model"
    );
    let (id, sealed): (Uuid, Vec<u8>) =
        sqlx::query_as("SELECT id,sealed FROM memory_provider_account_credentials")
            .fetch_one(&target.pool)
            .await
            .unwrap();
    let login = target
        .service
        .custody
        .open_account(tenant, "claude-subscription", id, 1, &sealed)
        .unwrap();
    assert!(login.0.starts_with(b"sk-ant-oat01-invented"));
}
