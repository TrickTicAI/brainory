use super::*;

fn headers(token: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        format!("Bearer {token}").parse().unwrap(),
    );
    headers
}

#[tokio::test]
async fn service_credentials_sharing_a_grant_retain_exact_distinct_identity() {
    let (a, scope, fence, first_token, _) = tests::fixture().await;
    let first = a.principal(&headers(&first_token), true).await.unwrap();
    let (credential, grant): (Uuid, Uuid) =
        sqlx::query_as("SELECT id,grant_id FROM memory_service_credentials WHERE token_hash=$1")
            .bind(crate::auth::hash_secret(&first_token))
            .fetch_one(&a.pool)
            .await
            .unwrap();
    assert_eq!(first.credential_class, CredentialClass::Service);
    assert_eq!(first.credential_id, credential);
    assert_eq!(first.grant_id, grant);
    assert_eq!(first.scope, scope);
    assert_eq!(first.fence, fence);

    let second_id = Uuid::new_v4();
    let second_token = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO memory_service_credentials(id,grant_id,token_hash,expires_at) VALUES($1,$2,$3,clock_timestamp()+interval '1 hour')")
        .bind(second_id).bind(grant).bind(crate::auth::hash_secret(&second_token))
        .execute(&a.pool).await.unwrap();
    let second = a.principal(&headers(&second_token), true).await.unwrap();
    assert_eq!(second.credential_class, CredentialClass::Service);
    assert_eq!(second.credential_id, second_id);
    assert_eq!(second.grant_id, first.grant_id);
    assert_eq!(second.scope, first.scope);
    assert_eq!(second.fence, first.fence);
    assert!(!second.same_credential(&first));
    assert!(first.same_credential(&a.principal(&headers(&first_token), true).await.unwrap()));

    sqlx::query("UPDATE memory_service_credentials SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(first.credential_id)
        .execute(&a.pool)
        .await
        .unwrap();
    assert_eq!(
        a.principal(&headers(&first_token), true)
            .await
            .unwrap_err()
            .status,
        StatusCode::FORBIDDEN
    );
    assert!(second.same_credential(&a.principal(&headers(&second_token), true).await.unwrap()));
    // The still-live service credential cannot override its owner's revocation.
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(grant)
        .execute(&a.pool)
        .await
        .unwrap();
    assert_eq!(
        a.principal(&headers(&second_token), true)
            .await
            .unwrap_err()
            .status,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn agent_identity_never_becomes_service_or_owner_login_authority() {
    let (a, _, _, service_token, agent_token) = tests::fixture().await;
    let grant: Uuid = sqlx::query_scalar("SELECT id FROM memory_facade_grants WHERE token_hash=$1")
        .bind(crate::auth::hash_secret(&agent_token))
        .fetch_one(&a.pool)
        .await
        .unwrap();
    // Preserve both fields even when a legacy grant's credential ID differs.
    let credential = Uuid::new_v4();
    sqlx::query("UPDATE memory_facade_grants SET credential_id=$2 WHERE id=$1")
        .bind(grant)
        .bind(credential)
        .execute(&a.pool)
        .await
        .unwrap();
    let agent = a.principal(&headers(&agent_token), false).await.unwrap();
    assert_eq!(agent.credential_class, CredentialClass::Agent);
    assert_eq!(agent.credential_id, credential);
    assert_eq!(agent.grant_id, grant);
    assert_eq!(agent.scope.actor_kind, ActorKind::Agent);
    assert!(a.principal(&headers(&agent_token), true).await.is_err());
    assert!(a.principal(&headers(&service_token), false).await.is_err());
    let owner = a.principal(&headers(&service_token), true).await.unwrap();
    assert!(!agent.same_credential(&owner));
    for token in [
        "synthetic-browser-owner-token".to_string(),
        owner.grant_id.to_string(),
        owner.scope.actor_id.to_string(),
    ] {
        assert!(a.principal(&headers(&token), true).await.is_err());
        assert!(a.principal(&headers(&token), false).await.is_err());
    }
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(grant)
        .execute(&a.pool)
        .await
        .unwrap();
    assert_eq!(
        a.principal(&headers(&agent_token), false)
            .await
            .unwrap_err()
            .status,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn resolved_credential_identity_is_not_added_to_negotiation_dto() {
    let (a, scope, _, service_token, _) = tests::fixture().await;
    let reply = tests::request(
        &a,
        "/api/v1/memory/ade/negotiate",
        &service_token,
        json!(Negotiation {
            contract_version: ADAPTER_VERSION.into(),
            scope
        }),
    )
    .await;
    assert_eq!(reply.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(reply.into_body(), 65536)
        .await
        .unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    let _: AuthorityCapabilities = serde_json::from_value(value.clone()).unwrap();
    for field in ["credential_class", "credential_id", "grant_id"] {
        assert!(value.get(field).is_none());
        assert!(value["scope"].get(field).is_none());
    }
    assert!(value["controls_version"].is_null());
    assert_eq!(value["inventory_complete"], false);
}
