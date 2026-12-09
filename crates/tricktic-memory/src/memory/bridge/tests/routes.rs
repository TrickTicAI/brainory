use super::*;

#[test]
fn rerank_controls_require_owner_model_management() {
    let routes = catalog::registry()
        .iter()
        .filter(|r| r.path.starts_with("/rerank/"))
        .collect::<Vec<_>>();
    assert_eq!(routes.len(), 10);
    let mut owner = scope();
    owner.capabilities.push("memory.manage_models".into());
    for route in routes {
        assert!(route.extension);
        assert_eq!(route.capability, "memory.manage_models");
        assert_eq!(route.source, format!("/api/memory/v1{}", route.path));
        assert!(catalog::discoverable(route, &owner, &fence()));
        let mut agent = owner.clone();
        agent.actor_kind = ActorKind::Agent;
        assert!(!catalog::discoverable(route, &agent, &fence()));
    }
}

#[test]
fn embedding_reindex_controls_are_discoverable_only_to_model_management_owners() {
    let routes = catalog::registry()
        .iter()
        .filter(|r| r.path.starts_with("/embeddings/"))
        .collect::<Vec<_>>();
    assert_eq!(routes.len(), 11);
    let mut owner = scope();
    owner.capabilities.push("memory.manage_models".into());
    for route in routes {
        assert_eq!(route.capability, "memory.manage_models");
        assert!(catalog::discoverable(route, &owner, &fence()));
        let mut agent = owner.clone();
        agent.actor_kind = ActorKind::Agent;
        assert!(!catalog::discoverable(route, &agent, &fence()));
    }
}

#[test]
fn provider_budget_discovery_requires_owner_model_management_and_controls_contract() {
    for (method, path) in [
        ("GET", "/settings/memory-budget"),
        ("PUT", "/settings/memory-budget"),
        ("GET", "/settings/memory-usage"),
    ] {
        let route = catalog::registry()
            .iter()
            .find(|r| r.method == method && r.path == path)
            .unwrap();
        assert!(route.extension);
        assert_eq!(route.source, format!("/api/memory/v1{path}"));
        let mut owner = scope();
        assert!(!catalog::discoverable(route, &owner, &fence()));
        owner.capabilities.push("memory.manage_models".into());
        assert!(catalog::discoverable(route, &owner, &fence()));
        owner.actor_kind = ActorKind::Agent;
        assert!(!catalog::discoverable(route, &owner, &fence()));
    }
}

#[tokio::test]
async fn scoped_roundtrip_preserves_query_body_and_metadata_and_replays_once() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let server = upstream::server().await;
    let f = fixture(&pool, &server.url).await;
    let (status, body, headers) = call(
        &f,
        "GET",
        "/items?limit=20&offset=7&as_of=2026-01-01",
        Value::Null,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["next_cursor"], "opaque-cursor");
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(headers["x-memory-authority-epoch"], "1");
    server.backend.change(|d| {
        assert_eq!(d.seen.len(), 1);
        assert_eq!(
            d.seen[0].query.as_deref(),
            Some("limit=20&offset=7&as_of=2026-01-01")
        );
        assert_eq!(d.seen[0].scope, f.binding.scope);
    });
    for _ in 0..2 {
        assert_eq!(
            call(
                &f,
                "POST",
                "/candidates",
                json!({"text":"synthetic fact"}),
                &mutation_headers()
            )
            .await
            .0,
            StatusCode::OK
        );
    }
    assert_eq!(
        call(
            &f,
            "POST",
            "/candidates",
            json!({"text":"changed"}),
            &mutation_headers()
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    server.backend.change(|d| assert_eq!(d.writes, 1));
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT operation,outcome FROM memory_facade_audit WHERE grant_id=$1")
            .bind(f.grant)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(rows.len(), 4);
    assert!(!format!("{rows:?}").contains("synthetic fact"));
}
#[tokio::test]
async fn wrong_tenant_forged_scope_expired_and_revoked_grants_never_dispatch() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let server = upstream::server().await;
    let mut f = fixture(&pool, &server.url).await;
    let other = fixture(&pool, &server.url).await;
    let original = f.binding.scope.binding_id;
    f.binding.scope.binding_id = other.binding.scope.binding_id;
    assert_eq!(
        call(&f, "GET", "/items", Value::Null, &[]).await.0,
        StatusCode::NOT_FOUND
    );
    f.binding.scope.binding_id = original;
    for path in [
        "/items?project_id=foreign",
        "/items?sensitivity=secret",
        "/items?owner_id=forged",
    ] {
        assert_eq!(
            call(&f, "GET", path, Value::Null, &[]).await.0,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        call(
            &f,
            "POST",
            "/candidates",
            json!({"actor_id":Uuid::new_v4()}),
            &mutation_headers()
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    sqlx::query("UPDATE memory_facade_grants SET expires_at=now()-interval '1 second' WHERE id=$1")
        .bind(f.grant)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        call(&f, "GET", "/items", Value::Null, &[]).await.0,
        StatusCode::NOT_FOUND
    );
    sqlx::query("UPDATE memory_facade_grants SET expires_at=now()+interval '1 hour',revoked_at=now() WHERE id=$1").bind(f.grant).execute(&pool).await.unwrap();
    assert_eq!(
        call(&f, "GET", "/items", Value::Null, &[]).await.0,
        StatusCode::NOT_FOUND
    );
    server.backend.change(|d| assert!(d.seen.is_empty()));
}
#[tokio::test]
async fn old_authority_and_old_client_cannot_claim_policy_or_write_success() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let server = upstream::server().await;
    let f = fixture(&pool, &server.url).await;
    server.backend.change(|d| d.old = true);
    let (status, body, _) = call(&f, "GET", "/controls/capabilities", Value::Null, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["coverage_complete"], false);
    assert_eq!(body["operations"], json!([]));
    assert_eq!(
        call(
            &f,
            "PUT",
            "/controls/policy",
            json!({"mode":"off"}),
            &mutation_headers()
        )
        .await
        .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    server.backend.change(|d| d.old = false);
    assert_eq!(
        call(&f, "POST", "/candidates", json!({"text":"legacy"}), &[])
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let mut headers = mutation_headers();
    headers[1].1 = "[0,0,0]";
    assert_eq!(
        call(&f, "POST", "/candidates", json!({"text":"stale"}), &headers)
            .await
            .0,
        StatusCode::CONFLICT
    );
    server.backend.change(|d| assert_eq!(d.writes, 0));
}
#[tokio::test]
async fn policy_modes_gate_reads_writes_and_report_pending_coverage() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let server = upstream::server().await;
    let f = fixture(&pool, &server.url).await;
    let tool = |name| json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":{}}});
    server.backend.change(|d| d.fence.mode = Mode::ReadOnly);
    assert_eq!(
        call(&f, "POST", "/mcp", tool("remember"), &mutation_headers())
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(&f, "POST", "/mcp", tool("recall"), &mutation_headers())
            .await
            .0,
        StatusCode::OK
    );
    server.backend.change(|d| d.fence.mode = Mode::Off);
    assert_eq!(
        call(&f, "POST", "/mcp", tool("recall"), &mutation_headers())
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(&f, "GET", "/items", Value::Null, &[]).await.0,
        StatusCode::OK
    );
    server.backend.change(|d| d.complete = false);
    let mut headers = mutation_headers();
    headers[2].1 = "policy-update";
    let (status, body, _) = call(
        &f,
        "PUT",
        "/controls/policy",
        json!({"mode":"off"}),
        &headers,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(body["application"], "pending");
}
#[tokio::test]
async fn late_response_cannot_cross_policy_or_revocation_fences() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let server = upstream::server().await;
    let f = fixture(&pool, &server.url).await;
    server.backend.change(|d| d.delay = true);
    let request = call(&f, "GET", "/items", Value::Null, &[]);
    let change = async {
        server.backend.started().await;
        server.backend.change(|d| d.fence.policy_epochs[0] += 1);
        server.backend.release();
    };
    let (response, _) = tokio::join!(request, change);
    assert_eq!(response.0, StatusCode::CONFLICT);
    assert!(response.1.get("items").is_none());
    let request = call(&f, "GET", "/items", Value::Null, &[]);
    let change = async {
        server.backend.started().await;
        sqlx::query("UPDATE client_access_tokens SET revoked_at=now() WHERE token_hash=$1")
            .bind(crate::auth::hash_secret(&f.token))
            .execute(&pool)
            .await
            .unwrap();
        server.backend.release();
    };
    let (response, _) = tokio::join!(request, change);
    assert_eq!(response.0, StatusCode::FORBIDDEN);
    assert!(response.1.get("items").is_none());
}
#[tokio::test]
async fn timeout_after_commit_has_unknown_outcome_and_retry_reuses_receipt() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let server = upstream::server().await;
    let mut f = fixture(&pool, &server.url).await;
    f.bridge.timeout = Duration::from_millis(300);
    server.backend.change(|d| d.delay = true);
    let (status, body, _) = call(
        &f,
        "POST",
        "/candidates",
        json!({"text":"once"}),
        &mutation_headers(),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["code"], "outcome_unknown");
    server.backend.change(|d| d.delay = false);
    server.backend.release();
    f.bridge.timeout = Duration::from_secs(3);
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
async fn errors_are_redacted_and_retry_after_is_bounded() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let server = upstream::server().await;
    let f = fixture(&pool, &server.url).await;
    server.backend.change(|d| d.failure = true);
    let (status, body, headers) = call(&f, "GET", "/items", Value::Null, &[]).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["code"], "rate_limited");
    assert_eq!(headers["retry-after"], "60");
}

#[tokio::test]
async fn draft_acknowledgement_is_not_policy_application() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let server = upstream::server().await;
    let f = fixture(&pool, &server.url).await;
    // Fixture deliberately acknowledges the mutation without changing Learn.
    let (status, body, _) = call(
        &f,
        "PUT",
        "/controls/policy",
        json!({"mode":"off"}),
        &mutation_headers(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["code"], "upstream_invalid_response");
}

#[tokio::test]
async fn entity_merge_preview_requires_negotiated_authority_content_grant_and_fence() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let server = upstream::server().await;
    let f = fixture(&pool, &server.url).await;
    let path = "/entities/entity-a/merge-preview";
    let body = json!({"target_entity_id":"entity-b"});
    server.backend.change(|d| d.old = true);
    assert_eq!(
        call(&f, "POST", path, body.clone(), &mutation_headers())
            .await
            .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    server.backend.change(|d| d.old = false);
    assert_eq!(
        call(&f, "POST", path, body.clone(), &[]).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(&f, "POST", path, body.clone(), &mutation_headers())
            .await
            .0,
        StatusCode::OK
    );
    server.backend.change(|d| {
        assert_eq!(d.seen.len(), 1);
        assert_eq!(
            d.seen[0].path,
            "/api/memory/v1/entities/entity-a/merge-preview"
        );
        assert_eq!(d.seen[0].body, body);
    });
    sqlx::query("UPDATE memory_facade_grants SET read_only=true, revision=revision+1 WHERE id=$1")
        .bind(f.grant)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        call(&f, "POST", path, body, &mutation_headers()).await.0,
        StatusCode::FORBIDDEN
    );
    server.backend.change(|d| assert_eq!(d.seen.len(), 1));
}

#[tokio::test]
async fn lookup_error_codes_survive_bridge_redaction() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let server = upstream::server().await;
    let f = fixture(&pool, &server.url).await;
    for code in ["provider_timeout","request_timeout","provider_unavailable","rate_limited","internal","private-provider-body"] {
        server.backend.change(|d| { d.failure=true; d.failure_code=Some(code); });
        let (_, body, _) = call(&f,"GET","/items",Value::Null,&[]).await;
        assert_eq!(body["code"],if code=="private-provider-body" { "upstream_invalid_response" } else { code });
        assert!(!body.to_string().contains("synthetic-scoped-authority-credential"));
    }
}
