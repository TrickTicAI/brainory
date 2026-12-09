use super::*;

#[tokio::test]
async fn delivery_uses_owner_agent_address_without_rebinding_or_reissuing_credentials() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let id = f.request(Action::Install, "install").await.unwrap();
    let original = f.delivery(id).await.unwrap().credential.unwrap();
    assert_eq!(original.origin, "https://memory.example.invalid");

    for mode in ["address", "certificate"] {
        sqlx::query("INSERT INTO memory_site_address(mode,site_origin,agent_origin,site_port,agent_port) VALUES($1,'https://settings.example.invalid','https://agents.example.invalid:8444',8443,8444) ON CONFLICT(only_row) DO UPDATE SET mode=excluded.mode")
            .bind(mode).execute(&f.pool).await.unwrap();
        let delivered = f.delivery(id).await.unwrap();
        assert_eq!(delivered.client_id, f.client);
        assert_eq!(delivered.binding_id, f.scope.binding_id);
        let credential = delivered.credential.unwrap();
        assert_eq!(credential.origin, "https://agents.example.invalid:8444");
        assert_eq!(credential.id, original.id);
        assert_eq!(credential.token, original.token);
        assert_eq!(credential.expires_at, original.expires_at);
    }
    let enrolled = f
        .fleet
        .enroll(
            &f.scope,
            &f.fence,
            AttestedHome {
                host: f.host,
                daemon: f.daemon,
                home: Home {
                    path: "/synthetic/owner".into(),
                    account: "fixture".into(),
                    uid: 1234,
                },
                authority_origin: original.origin.clone(),
            },
        )
        .await
        .unwrap();
    assert_eq!(enrolled, f.client);
    let stored: String = sqlx::query_scalar("SELECT origin FROM memory_clients WHERE id=$1")
        .bind(f.client)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(stored, original.origin);

    // A local-only install or an address without an agent endpoint retains
    // the existing enrollment origin. No guessed hostnames or request headers.
    sqlx::query("UPDATE memory_site_address SET mode='local'")
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        f.delivery(id).await.unwrap().credential.unwrap().origin,
        original.origin
    );
    sqlx::query("UPDATE memory_site_address SET mode='address',agent_origin=NULL")
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        f.delivery(id).await.unwrap().credential.unwrap().origin,
        original.origin
    );
}
