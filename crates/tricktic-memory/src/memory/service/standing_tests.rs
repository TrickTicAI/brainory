//! EX-162: the account-wide standing default and the owner's instruction list.
use super::ade_routes_tests::{owner, Owner};
use super::*;

/// Another scope of the same account, enabled like the fixture's own.
async fn sibling(o: &Owner, scope_type: &str) -> (Scope, Fence) {
    let (binding, grant) = (Uuid::new_v4(), Uuid::new_v4());
    let repository = (scope_type == "project").then(Uuid::new_v4);
    let upstream = format!("repo-{}", &Uuid::new_v4().simple().to_string()[..12]);
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,$4,$5)")
        .bind(binding).bind(o.scope.tenant_id).bind(repository).bind(scope_type).bind(&upstream).execute(&o.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode,paused) VALUES($1,false,ARRAY[1,1,1],1,false,'off',true)")
        .bind(binding).execute(&o.pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$1,$4,ARRAY['normal','internal','sensitive'],false,now()+interval '1 hour')")
        .bind(grant).bind(binding).bind(o.scope.actor_id).bind(&o.scope.capabilities).execute(&o.pool).await.unwrap();
    serving::enable(&o.pool, binding, false).await.unwrap();
    o.authority.grant_principal(grant).await.unwrap()
}

async fn call(
    o: &Owner,
    (scope, fence): &(Scope, Fence),
    method: &str,
    path: &str,
    revision: Option<i64>,
    key: &str,
    body: Value,
) -> (u16, Value) {
    let reply = o
        .authority
        .execute(Dispatch {
            contract_version: ADAPTER_VERSION.into(),
            request_id: Uuid::new_v4(),
            scope: scope.clone(),
            fence: fence.clone(),
            method: method.into(),
            path: if path.starts_with("/items/") {
                format!("/api/v1/memory{path}")
            } else {
                format!("/api/memory/v1{path}")
            },
            query: None,
            body,
            idempotency_key: (!key.is_empty()).then(|| key.to_owned()),
            expected_revision: revision.map(|r| r.to_string()),
            stream_cursor: None,
        })
        .await;
    match reply {
        Ok(reply) => (reply.status, reply.body),
        Err(failure) => (failure.status.as_u16(), json!({"code":failure.code})),
    }
}

#[tokio::test]
async fn account_default_is_owner_revisioned_and_reaches_every_scope_without_its_own_policy() {
    let o = owner("global_user").await;
    let global = (o.scope.clone(), o.fence.clone());
    let project = sibling(&o, "project").await;
    let other = sibling(&o, "project").await;
    let on = json!({"enabled":true,"max_bytes":6000});

    let (status, before) = call(
        &o,
        &global,
        "GET",
        "/standing-default",
        None,
        "",
        Value::Null,
    )
    .await;
    assert_eq!(status, 200, "{before}");
    assert_eq!(
        (before["revision"].as_i64(), before["enabled"].as_bool()),
        (Some(0), Some(false))
    );
    for scope in [&global, &project, &other] {
        let (_, list) = call(
            &o,
            scope,
            "GET",
            "/standing-instructions",
            None,
            "",
            Value::Null,
        )
        .await;
        assert_eq!(
            list["delivery"],
            json!({"enabled":false,"source":"off"}),
            "{list}"
        );
    }
    // Only the account's own memory saves the account-wide switch.
    let (status, _) = call(
        &o,
        &project,
        "PUT",
        "/standing-default",
        Some(0),
        "k0",
        on.clone(),
    )
    .await;
    assert_eq!(status, 403);
    let (status, _) = call(
        &o,
        &global,
        "PUT",
        "/standing-default",
        Some(0),
        "k1",
        json!({"enabled":true,"max_bytes":100}),
    )
    .await;
    assert_eq!(status, 400);

    let (status, saved) = call(
        &o,
        &global,
        "PUT",
        "/standing-default",
        Some(0),
        "k2",
        on.clone(),
    )
    .await;
    assert_eq!(status, 200, "{saved}");
    assert_eq!(
        (
            saved["revision"].as_i64(),
            saved["enabled"].as_bool(),
            saved["max_bytes"].as_i64()
        ),
        (Some(1), Some(true), Some(6000))
    );
    let (_, replay) = call(
        &o,
        &global,
        "PUT",
        "/standing-default",
        Some(0),
        "k2",
        on.clone(),
    )
    .await;
    assert_eq!(replay, saved);
    let (status, _) = call(
        &o,
        &global,
        "PUT",
        "/standing-default",
        Some(0),
        "k3",
        on.clone(),
    )
    .await;
    assert_eq!(status, 409);
    // Every scope follows it, a project never configured included.
    for scope in [&global, &project, &other] {
        let (_, list) = call(
            &o,
            scope,
            "GET",
            "/standing-instructions",
            None,
            "",
            Value::Null,
        )
        .await;
        assert_eq!(
            list["delivery"],
            json!({"enabled":true,"source":"account_default"}),
            "{list}"
        );
    }
    // A project's own owner policy wins in both directions.
    sqlx::query("UPDATE memory_item_store_state SET recall_composition_policy=$2,standing_brief_revision=2 WHERE binding_id=$1")
        .bind(project.0.binding_id)
        .bind(json!({"standing_enabled":false,"composition_enabled":false,"host_id":Uuid::new_v4(),"max_bytes":8000,"max_tokens":8000}))
        .execute(&o.pool).await.unwrap();
    let (_, list) = call(
        &o,
        &project,
        "GET",
        "/standing-instructions",
        None,
        "",
        Value::Null,
    )
    .await;
    assert_eq!(
        list["delivery"],
        json!({"enabled":false,"source":"project_policy_off"})
    );

    let (status, off) = call(
        &o,
        &global,
        "PUT",
        "/standing-default",
        Some(1),
        "k4",
        json!({"enabled":false,"max_bytes":6000}),
    )
    .await;
    assert_eq!(
        (status, off["revision"].as_i64(), off["enabled"].as_bool()),
        (200, Some(2), Some(false))
    );
    let (_, list) = call(
        &o,
        &other,
        "GET",
        "/standing-instructions",
        None,
        "",
        Value::Null,
    )
    .await;
    assert_eq!(list["delivery"]["source"], "off");
}

#[tokio::test]
async fn owner_adds_lists_edits_and_removes_a_standing_instruction() {
    let o = owner("global_user").await;
    let global = (o.scope.clone(), o.fence.clone());
    let designation = json!({"version":1,"key":"log-clock","intent":"owner_instruction",
        "reason":"Stable ordering across hosts.","qualifications":""});
    let body = json!({"content":"Use UTC in stored logs.","durable_instruction":designation});
    let (status, added) = call(
        &o,
        &global,
        "POST",
        "/standing-instructions",
        None,
        "add-1",
        body.clone(),
    )
    .await;
    assert_eq!(status, 200, "{added}");
    let id = added["item"]["id"].as_str().unwrap().to_owned();
    assert_eq!(added["item"]["durable_instruction"], designation);
    assert_eq!(added["item"]["content"], "Use UTC in stored logs.");
    // A retry with the same key resumes; it never adds a second instruction.
    let (status, again) = call(
        &o,
        &global,
        "POST",
        "/standing-instructions",
        None,
        "add-1",
        body,
    )
    .await;
    assert_eq!(
        (status, again["item"]["id"].as_str()),
        (200, Some(id.as_str())),
        "{again}"
    );
    let (status, _) = call(&o, &global, "POST", "/standing-instructions", None, "add-2",
        json!({"content":"x","durable_instruction":{"version":1,"key":"bad key","intent":"owner_instruction","reason":"r","qualifications":""}})).await;
    assert_eq!(status, 400);

    let (_, list) = call(
        &o,
        &global,
        "GET",
        "/standing-instructions",
        None,
        "",
        Value::Null,
    )
    .await;
    assert_eq!(list["items"].as_array().unwrap().len(), 1, "{list}");
    assert_eq!(list["items"][0]["id"], id);
    assert_eq!(list["scope"]["type"], "global_user");
    let revision = list["items"][0]["revision"].as_i64().unwrap();

    // Edit and remove are the existing owner item edit.
    let (status, edited) = call(&o, &global, "PATCH", &format!("/items/{id}"), Some(revision), "edit-1",
        json!({"operation":"edit","expected_revision":revision,"content":"Use UTC everywhere.","durable_instruction":designation})).await;
    assert_eq!(status, 200, "{edited}");
    let (id, revision) = (
        edited["item"]["id"].as_str().unwrap().to_owned(),
        revision + 1,
    );
    let (_, list) = call(
        &o,
        &global,
        "GET",
        "/standing-instructions",
        None,
        "",
        Value::Null,
    )
    .await;
    assert_eq!(list["items"][0]["content"], "Use UTC everywhere.");
    let (status, removed) = call(
        &o,
        &global,
        "PATCH",
        &format!("/items/{id}"),
        Some(revision),
        "remove-1",
        json!({"operation":"edit","expected_revision":revision,"durable_instruction":null}),
    )
    .await;
    assert_eq!(status, 200, "{removed}");
    let (_, list) = call(
        &o,
        &global,
        "GET",
        "/standing-instructions",
        None,
        "",
        Value::Null,
    )
    .await;
    assert!(list["items"].as_array().unwrap().is_empty(), "{list}");
}
