use super::*;
use crate::memory::providers::registry::defaults;
use axum::{body::Body, http::Request};
use tower::ServiceExt;

const PATH: &str = "/api/v1/memory/ade/synthetic-scope";

async fn fixture() -> (Authority, Scope, Fence, String, String) {
    let (a, s, mut f, owner, agent) = tests::fixture().await;
    sqlx::query("UPDATE memory_facade_grants SET read_only=false,capabilities=ARRAY['recall','remember','memory.inspect','memory.manage_models','memory.manage_clients','memory.manage_content'],sensitivities=ARRAY['normal','internal'] WHERE binding_id=$1 AND actor_kind='owner'")
        .bind(s.binding_id).execute(&a.pool).await.unwrap();
    sqlx::query("UPDATE memory_item_store_state SET mode='learn',policy_epochs[1]=policy_epochs[1]+1 WHERE binding_id=$1")
        .bind(s.binding_id)
        .execute(&a.pool)
        .await
        .unwrap();
    f.mode = Mode::Learn;
    f.policy_epochs[0] += 1;
    (a, s, f, owner, agent)
}

async fn send(a: &Authority, token: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let r = a
        .clone()
        .router()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = r.status();
    assert_eq!(r.headers()[header::CACHE_CONTROL], "no-store");
    let bytes = axum::body::to_bytes(r.into_body(), 65536).await.unwrap();
    // Axum's strict JSON extractor returns plain text for unknown fields.
    let body = if status == StatusCode::UNPROCESSABLE_ENTITY {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, body)
}

fn body(f: &Fence, name: &str) -> Value {
    json!({"contract_version":"memory.synthetic-scope.v1","name":name,
        "synthetic_only":true,"fence":f})
}

#[tokio::test]
async fn synthetic_scope_owner_enrollment_is_closed_and_never_follows_defaults() {
    let (a, parent, f, owner, _) = fixture().await;
    // A tempting account model/default and open policy must not be inherited.
    sqlx::query("INSERT INTO memory_account_model_defaults(account_id,surface,assignment,source_binding_id,revision) VALUES($1,'memory.distill',$2,$3,1)")
        .bind(parent.tenant_id).bind(json!({"state":"disabled"})).bind(parent.binding_id)
        .execute(&a.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_job_egress(binding_id,model_allowed,cloud_allowed) VALUES($1,true,true)")
        .bind(parent.binding_id).execute(&a.pool).await.unwrap();
    let (status, opened) = send(&a, &owner, PATH, body(&f, "synthetic-owner-canary")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(opened["created"], true);
    let s: Scope = serde_json::from_value(opened["scope"].clone()).unwrap();
    assert_eq!(s.sensitivities, ["normal"]);
    assert_eq!(s.actor_id, parent.actor_id);
    assert_ne!(s.binding_id, parent.binding_id);
    let child = s.binding_id;
    let policy: Value =
        sqlx::query_scalar("SELECT policy FROM memory_provider_policies WHERE scope_id=$1")
            .bind(child)
            .fetch_one(&a.pool)
            .await
            .unwrap();
    assert_eq!(policy["cloud_allowed"], false);
    assert_eq!(policy["endpoints"], json!([]));
    assert_eq!(policy["sensitivities"], json!(["normal"]));
    let egress: (bool, bool) = sqlx::query_as(
        "SELECT model_allowed,cloud_allowed FROM memory_job_egress WHERE binding_id=$1",
    )
    .bind(child)
    .fetch_one(&a.pool)
    .await
    .unwrap();
    assert_eq!(egress, (false, false));
    let mut tx = a.pool.begin().await.unwrap();
    defaults::adopt_template(&mut tx, parent.tenant_id, child)
        .await
        .unwrap();
    assert_eq!(
        defaults::follow(&mut tx, parent.tenant_id, child)
            .await
            .unwrap(),
        0
    );
    tx.commit().await.unwrap();
    // The recurring worker is guarded too, including after default revisions.
    sqlx::query("UPDATE memory_account_model_defaults SET revision=revision+1 WHERE account_id=$1")
        .bind(parent.tenant_id)
        .execute(&a.pool)
        .await
        .unwrap();
    defaults::reconcile(&a.context).await.unwrap();
    let models: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memory_provider_assignments WHERE binding_id=$1")
            .bind(child)
            .fetch_one(&a.pool)
            .await
            .unwrap();
    assert_eq!(models, 0);
    let unchanged: Value =
        sqlx::query_scalar("SELECT policy FROM memory_provider_policies WHERE scope_id=$1")
            .bind(child)
            .fetch_one(&a.pool)
            .await
            .unwrap();
    assert_eq!(unchanged, policy);
    // The returned credential is a real, independently scoped service credential.
    let token = opened["token"].as_str().unwrap();
    let (status, _) = send(
        &a,
        token,
        "/api/v1/memory/ade/negotiate",
        json!({"contract_version":ADAPTER_VERSION,"scope":s}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = send(
        &a,
        token,
        "/api/v1/memory/ade/negotiate",
        json!({"contract_version":ADAPTER_VERSION,"scope":parent}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let capped: bool = sqlx::query_scalar("SELECT child.expires_at<=parent.expires_at AND child.expires_at<=clock_timestamp()+interval '1 hour' FROM memory_service_credentials child JOIN memory_service_credentials parent ON parent.token_hash=$2 WHERE child.token_hash=$1")
        .bind(crate::auth::hash_secret(token)).bind(crate::auth::hash_secret(&owner))
        .fetch_one(&a.pool).await.unwrap();
    assert!(capped);
}

#[tokio::test]
async fn synthetic_scope_reconnect_preserves_budget_and_refuses_revoked_or_existing_project() {
    let (a, parent, f, owner, _) = fixture().await;
    let request = body(&f, "synthetic-stable-canary");
    let (status, first) = send(&a, &owner, PATH, request.clone()).await;
    assert_eq!(status, StatusCode::OK);
    let child: Uuid = serde_json::from_value(first["scope"]["binding_id"].clone()).unwrap();
    sqlx::query("INSERT INTO memory_jev_config(binding_id,configuration,calls,reserved_microusd) VALUES($1,$2,17,9000)")
        .bind(child).bind(json!(memory_protocol::memory::providers::jev::Config::default()))
        .execute(&a.pool).await.unwrap();
    let (status, next) = send(&a, &owner, PATH, request.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(next["created"], false);
    assert_eq!(next["scope"], first["scope"]);
    assert_ne!(next["token"], first["token"]);
    let used: (i64, i64) =
        sqlx::query_as("SELECT calls,reserved_microusd FROM memory_jev_config WHERE binding_id=$1")
            .bind(child)
            .fetch_one(&a.pool)
            .await
            .unwrap();
    assert_eq!(used, (17, 9000));
    sqlx::query("UPDATE memory_facade_bindings SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(child)
        .execute(&a.pool)
        .await
        .unwrap();
    assert_eq!(
        send(&a, &owner, PATH, request).await.0,
        StatusCode::FORBIDDEN
    );
    // A private project with a synthetic-looking name is not adoptable.
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,'project','synthetic-collision')")
        .bind(Uuid::new_v4()).bind(parent.tenant_id).bind(Uuid::new_v4())
        .execute(&a.pool).await.unwrap();
    assert_eq!(
        send(&a, &owner, PATH, body(&f, "synthetic-collision"))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn synthetic_scope_refuses_agents_stale_fences_and_unapproved_authority() {
    let (a, parent, f, owner, agent) = fixture().await;
    let request = body(&f, "synthetic-auth-canary");
    assert_eq!(
        send(&a, &agent, PATH, request.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    let mut bad = request.clone();
    bad["synthetic_only"] = json!(false);
    assert_eq!(send(&a, &owner, PATH, bad).await.0, StatusCode::BAD_REQUEST);
    let mut stale = request.clone();
    stale["fence"]["permission_revision"] = json!(999);
    assert_eq!(send(&a, &owner, PATH, stale).await.0, StatusCode::CONFLICT);
    let mut forged = request.clone();
    forged["tenant_id"] = json!(Uuid::new_v4());
    assert_eq!(
        send(&a, &owner, PATH, forged).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    sqlx::query("UPDATE memory_facade_grants SET capabilities=array_remove(capabilities,'memory.manage_models') WHERE binding_id=$1 AND actor_kind='owner'")
        .bind(parent.binding_id).execute(&a.pool).await.unwrap();
    assert_eq!(
        send(&a, &owner, PATH, request).await.0,
        StatusCode::FORBIDDEN
    );
    let created: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_synthetic_scopes s JOIN memory_facade_bindings b ON b.id=s.binding_id WHERE b.account_id=$1")
        .bind(parent.tenant_id).fetch_one(&a.pool).await.unwrap();
    assert_eq!(created, 0);
}
