use super::*;

#[tokio::test]
async fn agent_tokens_are_explicit_scoped_and_cannot_use_owner_or_readonly_writes() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let server = upstream::server().await;
    let mut f = fixture(&pool, &server.url).await;
    f.token = format!("rsm_synthetic_{}", Uuid::new_v4());
    sqlx::query("UPDATE memory_facade_grants SET actor_kind='agent',token_hash=$2,read_only=true WHERE id=$1").bind(f.grant).bind(crate::auth::hash_secret(&f.token)).execute(&pool).await.unwrap();
    let tools = call(&f, "GET", "/mcp/read-only/tools", Value::Null, &[]).await;
    assert_eq!(tools.0, StatusCode::OK);
    assert_eq!(tools.1["tools"], json!([{"name":"recall"}]));
    assert_eq!(
        call(&f, "GET", "/items", Value::Null, &[]).await.0,
        StatusCode::FORBIDDEN
    );
    let remember = json!({"jsonrpc":"2.0","id":1,"method":"remember","params":{"text":"denied"}});
    assert_eq!(
        call(&f, "POST", "/mcp", remember, &mutation_headers())
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let recall = json!({"jsonrpc":"2.0","id":2,"method":"recall","params":{"query":"allowed"}});
    assert_eq!(
        call(&f, "POST", "/mcp/read-only", recall, &[]).await.0,
        StatusCode::OK
    );
    sqlx::query("UPDATE memory_facade_grants SET expires_at=clock_timestamp()-interval '1 second' WHERE id=$1").bind(f.grant).execute(&pool).await.unwrap();
    assert_eq!(
        call(&f, "GET", "/mcp/tools", Value::Null, &[]).await.0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn invalid_credentials_unknown_rpc_and_unregistered_routes_cannot_bypass_facade() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let server = upstream::server().await;
    let mut f = fixture(&pool, &server.url).await;
    let original = f.token.clone();
    for token in [
        "invalid",
        "rsm_expired",
        "rsd_synthetic",
        "rsor_synthetic",
        "rss_synthetic",
    ] {
        f.token = token.into();
        assert_eq!(
            call(&f, "GET", "/items", Value::Null, &[]).await.0,
            StatusCode::FORBIDDEN
        );
    }
    f.token = original;
    let (status, body, _) = call(
        &f,
        "POST",
        "/mcp",
        json!({"jsonrpc":"2.0","id":7,"method":"execute_shell","params":{}}),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["error"]["code"], -32601);
    assert_eq!(body["id"], 7);
    for path in [
        "/raw/sql",
        "/api/v1/memory/mcp",
        "/cli",
        "/upstream",
        "/providers/unknown/invoke",
    ] {
        assert_eq!(
            call(
                &f,
                "POST",
                path,
                json!({"tenant_id":"forged"}),
                &mutation_headers()
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
    }
    server.backend.change(|d| assert!(d.seen.is_empty()));
}

#[tokio::test]
async fn cancellation_leaves_audit_admission_and_no_second_writer() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let server = upstream::server().await;
    let f = fixture(&pool, &server.url).await;
    server.backend.change(|d| d.delay = true);
    {
        let headers = mutation_headers();
        let request = call(&f, "POST", "/candidates", json!({"text":"once"}), &headers);
        tokio::pin!(request);
        tokio::select! { _=&mut request=>panic!("must remain in flight"), _=server.backend.started()=>() }
        // Dropping the request cancels its outbound future; remote commit may
        // have happened and must remain discoverable through the original key.
    }
    let state: String =
        sqlx::query_scalar("SELECT outcome FROM memory_facade_audit WHERE grant_id=$1")
            .bind(f.grant)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(state, "admitted");
    server.backend.change(|d| {
        assert_eq!(d.writes, 1);
        d.delay = false;
    });
    server.backend.release();
    assert_eq!(
        call(
            &f,
            "POST",
            "/candidates",
            json!({"text":"once"}),
            &mutation_headers()
        )
        .await
        .0,
        StatusCode::OK
    );
    server.backend.change(|d| assert_eq!(d.writes, 1));
}

#[tokio::test]
async fn binding_revocation_is_revision_bound_and_cannot_expand_scope() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let server = upstream::server().await;
    let f = fixture(&pool, &server.url).await;
    let (status, body, _) = call(&f, "GET", "/bindings", Value::Null, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["items"].as_array().unwrap().len(), 1);
    assert!(!body.to_string().contains("base_url"));
    assert!(!body.to_string().contains("credential_id"));
    assert_eq!(
        call(
            &f,
            "DELETE",
            "/binding",
            Value::Null,
            &[("if-match", "\"0\"")]
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(
            &f,
            "DELETE",
            "/binding",
            Value::Null,
            &[("if-match", "\"1\"")]
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        call(&f, "GET", "/items", Value::Null, &[]).await.0,
        StatusCode::NOT_FOUND
    );
    server.backend.change(|d| assert!(d.seen.is_empty()));
}

#[test]
fn incomplete_stale_duplicate_inventory_never_claims_off_protection() {
    let mut caps = AuthorityCapabilities {
        business_context_version: None,
        contract_version: ADAPTER_VERSION.into(),
        controls_version: Some(CONTROLS_VERSION.into()),
        scope: scope(),
        fence: fence(),
        operations: vec![],
        expires_at: time::OffsetDateTime::now_utc().unix_timestamp() + 30,
        atomic_idempotency: true,
        commit_fencing: true,
        scoped_resources: true,
        inventory_complete: true,
        required_components: vec![Uuid::nil()],
        coverage: vec![Coverage {
            component_id: Uuid::nil(),
            state: CoverageState::Verified,
            observed_policy_epochs: vec![1, 1, 1],
            expires_at: time::OffsetDateTime::now_utc().unix_timestamp() + 30,
        }],
    };
    assert!(transport::coverage(&caps));
    caps.required_components.push(Uuid::nil());
    let mut extra = caps.coverage[0].clone();
    extra.component_id = Uuid::new_v4();
    caps.coverage.push(extra);
    assert!(!transport::coverage(&caps));
    caps.required_components.pop();
    caps.coverage.pop();
    caps.inventory_complete = false;
    assert!(!transport::coverage(&caps));
    caps.inventory_complete = true;
    caps.required_components.push(Uuid::new_v4());
    assert!(!transport::coverage(&caps));
    caps.required_components.pop();
    caps.coverage.push(caps.coverage[0].clone());
    assert!(!transport::coverage(&caps));
    caps.coverage.pop();
    caps.coverage[0].expires_at = 0;
    assert!(!transport::coverage(&caps));
    caps.coverage[0].expires_at = time::OffsetDateTime::now_utc().unix_timestamp() + 30;
    caps.coverage[0].observed_policy_epochs[0] = 2;
    assert!(!transport::coverage(&caps));
}

#[tokio::test]
async fn global_user_scope_requires_an_explicit_owner_binding() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let server = upstream::server().await;
    let f = fixture(&pool, &server.url).await;
    assert_eq!(
        call(&f, "GET", "/items?scope_type=global_user", Value::Null, &[])
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    sqlx::query("UPDATE memory_facade_bindings SET scope_type='global_user',repository_id=NULL,upstream_project_id='wrong-owner',revision=revision+1 WHERE id=$1").bind(f.binding.scope.binding_id).execute(&pool).await.unwrap();
    assert_eq!(
        call(&f, "GET", "/items", Value::Null, &[]).await.0,
        StatusCode::FORBIDDEN
    );
    sqlx::query(
        "UPDATE memory_facade_bindings SET upstream_project_id=$2,revision=revision+1 WHERE id=$1",
    )
    .bind(f.binding.scope.binding_id)
    .bind(&f.binding.scope.upstream_owner_id)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        call(
            &f,
            "GET",
            "/items?scope_type=global_user&scope_id=synthetic-owner",
            Value::Null,
            &[]
        )
        .await
        .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn ade_operator_requires_its_own_memory_grant_and_live_native_credential() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let server = upstream::server().await;
    let mut f = fixture(&pool, &server.url).await;
    let user: Uuid = sqlx::query_scalar("SELECT user_id FROM memory_facade_accounts WHERE id=$1")
        .bind(f.binding.scope.tenant_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let email = format!("memory-{}@example.test", Uuid::new_v4());
    let operator: Uuid =
        sqlx::query_scalar("INSERT INTO operators(user_id,email) VALUES($1,$2) RETURNING id")
            .bind(user)
            .bind(&email)
            .fetch_one(&pool)
            .await
            .unwrap();
    let device:Uuid=sqlx::query_scalar("INSERT INTO operator_devices(operator_id,display_name,kind) VALUES($1,'memory ADE synthetic','browser') RETURNING id").bind(operator).fetch_one(&pool).await.unwrap();
    f.token = format!("rso_synthetic_{}", Uuid::new_v4());
    sqlx::query("INSERT INTO operator_access_tokens(device_id,token_hash,expires_at) VALUES($1,$2,clock_timestamp()+interval '1 hour')").bind(device).bind(crate::auth::hash_secret(&f.token)).execute(&pool).await.unwrap();
    std::sync::Arc::make_mut(&mut f.bridge.app.config).operator_allowed_emails =
        [email].into_iter().collect();
    assert_eq!(
        call(&f, "GET", "/items", Value::Null, &[]).await.0,
        StatusCode::NOT_FOUND
    );
    sqlx::query("UPDATE memory_facade_grants SET actor_id=$2,revision=revision+1 WHERE id=$1")
        .bind(f.grant)
        .bind(device)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        call(&f, "GET", "/items", Value::Null, &[]).await.0,
        StatusCode::OK
    );
    sqlx::query("UPDATE operator_devices SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(device)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        call(&f, "GET", "/items", Value::Null, &[]).await.0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn hosted_customer_binding_and_suspension_are_not_inferred_from_user_id() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let server = upstream::server().await;
    let mut f = fixture(&pool, &server.url).await;
    let user: Uuid = sqlx::query_scalar("SELECT user_id FROM memory_facade_accounts WHERE id=$1")
        .bind(f.binding.scope.tenant_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let customer = Uuid::new_v4();
    sqlx::query("INSERT INTO hosted_customers(customer_id,user_id,email,display_name,status) VALUES($1,$2,$3,'synthetic memory tenant','active')").bind(customer).bind(user).bind(format!("memory-{customer}@example.test")).execute(&pool).await.unwrap();
    std::sync::Arc::make_mut(&mut f.bridge.app.config)
        .hosted_pilot
        .enabled = true;
    assert_eq!(
        call(&f, "GET", "/items", Value::Null, &[]).await.0,
        StatusCode::NOT_FOUND
    );
    sqlx::query("UPDATE memory_facade_accounts SET customer_id=$2 WHERE id=$1")
        .bind(f.binding.scope.tenant_id)
        .bind(customer)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        call(&f, "GET", "/items", Value::Null, &[]).await.0,
        StatusCode::OK
    );
    sqlx::query("UPDATE hosted_customers SET status='suspended' WHERE customer_id=$1")
        .bind(customer)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        call(&f, "GET", "/items", Value::Null, &[]).await.0,
        StatusCode::FORBIDDEN
    );
}
#[tokio::test]
async fn read_context_keys_survive_with_read_only_admission() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let server = upstream::server().await;
    let f = fixture(&pool, &server.url).await;
    sqlx::query("UPDATE memory_facade_grants SET read_only=true WHERE id=$1")
        .bind(f.grant)
        .execute(&pool)
        .await
        .unwrap();
    server
        .backend
        .change(|d| d.fence.mode = memory_protocol::memory::Mode::ReadOnly);
    assert!(!catalog::registry()
        .iter()
        .find(|r| r.path == "/context-pack")
        .unwrap()
        .effect(&json!({})));
    let result = call(
        &f,
        "POST",
        "/context-pack",
        json!({"subject":{"kind":"free_text","text":"fixture"},"repository":"fixture"}),
        &[("idempotency-key", "context-read-key")],
    )
    .await;
    assert_eq!(result.0, StatusCode::OK);
    server.backend.change(|d| {
        assert_eq!(
            d.seen.last().unwrap().idempotency_key.as_deref(),
            Some("context-read-key")
        );
    });
    let result = call(
        &f,
        "POST",
        "/context-pack",
        json!({}),
        &[("idempotency-key", "invalid key")],
    )
    .await;
    assert_eq!(result.0, StatusCode::BAD_REQUEST);
}
