use super::*;
use crate::memory::store::items::Access;

async fn access(f: &Fixture) -> Access {
    f.fleet
        .store
        .access(&f.scope, &f.fence, "memory.manage_clients", true)
        .await
        .unwrap()
}

fn home(host: Uuid, daemon: Uuid) -> AttestedHome {
    AttestedHome {
        host,
        daemon,
        home: Home {
            account: "fixture".into(),
            path: "/synthetic/owner".into(),
            uid: 1234,
        },
        authority_origin: "https://memory.example.invalid".into(),
    }
}

async fn snapshot(f: &Fixture) -> Vec<Value> {
    let mut values = Vec::new();
    for table in [
        "memory_clients",
        "memory_client_commands",
        "memory_client_credentials",
        "memory_facade_grants",
        "memory_capture_sources",
        "memory_item_store_state",
    ] {
        let query = format!(
            "SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text),'[]'::jsonb) FROM {table} r"
        );
        values.push(sqlx::query_scalar(&query).fetch_one(&f.pool).await.unwrap());
    }
    values
}

#[tokio::test]
async fn enrollment_and_credential_command_roll_back_with_the_admitted_transaction() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let before = snapshot(&f).await;
    let mut a = access(&f).await;
    let new_host = Uuid::new_v4();
    let enrolled = admitted::enroll(&mut a, home(new_host, Uuid::new_v4()))
        .await
        .unwrap();
    assert_ne!(enrolled, f.client);
    let revision: i64 = sqlx::query_scalar("SELECT revision FROM memory_clients WHERE id=$1")
        .bind(f.client)
        .fetch_one(&mut *a.tx)
        .await
        .unwrap();
    let command = admitted::request(&mut a, f.host, Action::Install, revision, "atomic-install")
        .await
        .unwrap();
    let issued: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM memory_client_commands q JOIN memory_clients c ON c.id=q.client_id JOIN memory_client_credentials k ON k.grant_id=c.credential_id AND k.client_id=c.id JOIN memory_facade_grants g ON g.id=k.grant_id WHERE q.id=$1 AND g.revoked_at IS NULL)",
    )
    .bind(command)
    .fetch_one(&mut *a.tx)
    .await
    .unwrap();
    assert!(issued);
    a.tx.rollback().await.unwrap();
    assert_eq!(snapshot(&f).await, before);
}

#[tokio::test]
async fn matching_home_and_exact_command_retries_preserve_all_durable_rows() {
    if crate::db::test_support::skip_in_runtime_role_pass() {
        return;
    }
    let f = fixture().await;
    let mut a = access(&f).await;
    let revision: i64 = sqlx::query_scalar("SELECT revision FROM memory_clients WHERE id=$1")
        .bind(f.client)
        .fetch_one(&mut *a.tx)
        .await
        .unwrap();
    let command = admitted::request(&mut a, f.host, Action::Install, revision, "retry-install")
        .await
        .unwrap();
    a.commit().await.unwrap();
    let before = snapshot(&f).await;

    let mut a = access(&f).await;
    assert_eq!(
        admitted::enroll(&mut a, home(f.host, f.daemon))
            .await
            .unwrap(),
        f.client
    );
    // The original revision is intentionally stale after the first request.
    assert_eq!(
        admitted::request(&mut a, f.host, Action::Install, revision, "retry-install")
            .await
            .unwrap(),
        command
    );
    a.commit().await.unwrap();
    assert_eq!(snapshot(&f).await, before);

    let mut a = access(&f).await;
    assert!(matches!(
        admitted::request(&mut a, f.host, Action::Rotate, revision, "retry-install").await,
        Err(Error::Conflict)
    ));
    a.tx.rollback().await.unwrap();
    assert_eq!(snapshot(&f).await, before);

    let mut a = access(&f).await;
    assert!(matches!(
        admitted::enroll(&mut a, home(f.host, Uuid::new_v4())).await,
        Err(Error::Conflict)
    ));
    a.tx.rollback().await.unwrap();
    assert_eq!(snapshot(&f).await, before);
}
