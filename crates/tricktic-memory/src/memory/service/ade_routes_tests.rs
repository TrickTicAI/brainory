//! EX-13: every operation negotiate advertises to the ADE has a handler. A
//! route that reaches the store's fall-through answers `unavailable`, which the
//! ADE shows as an outage; this test keeps the catalog and handlers together.
use super::tests::request;
use super::*;
use crate::memory::runtime_authority::RuntimeAuthority;

/// Every capability the route catalog names, so negotiate advertises the most.
const ALL_CAPABILITIES: &[&str] = &[
    "recall",
    "remember",
    "correct",
    "forget",
    "memory.inspect",
    "memory.manage_content",
    "memory.manage_clients",
    "memory.manage_models",
    "memory.manage_recovery",
    "memory.manage_policy",
    "memory.manage_cases",
    "memory.export",
    "memory.erase",
    "memory.mark_useful",
    "memory.resolve_pointer",
    "memory.request_promotion",
    "memory.promotion_status",
    "memory.execute_promotion",
];

pub(super) struct Owner {
    pub pool: sqlx::PgPool,
    pub authority: Authority,
    pub scope: Scope,
    pub fence: Fence,
    pub ade: String,
}

/// A real, operator-enabled binding with an all-capability owner grant and an
/// ADE service credential, as `memory-service enable-binding` leaves it.
pub(super) async fn owner(scope_type: &str) -> Owner {
    owner_with_pool(
        crate::db::test_support::test_pool().await.unwrap(),
        scope_type,
    )
    .await
}

pub(super) async fn owner_with_pool(pool: sqlx::PgPool, scope_type: &str) -> Owner {
    let user: Uuid = sqlx::query_scalar(
        "INSERT INTO users(display_name) VALUES('synthetic ade owner') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let owner = format!("owner-{}", Uuid::new_v4());
    let (authority, tenant, binding, grant) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let (repository, upstream) = if scope_type == "project" {
        (
            Some(Uuid::new_v4()),
            format!("repo-{}", &Uuid::new_v4().simple().to_string()[..12]),
        )
    } else {
        (None, owner.clone())
    };
    let caps: Vec<String> = ALL_CAPABILITIES.iter().map(|c| c.to_string()).collect();
    sqlx::query("INSERT INTO memory_facade_authorities(id,installation_id,base_url,epoch) VALUES($1,$2,'http://127.0.0.1:1',1)").bind(authority).bind(Uuid::new_v4()).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES($1,$2,$3,$4)").bind(tenant).bind(user).bind(authority).bind(&owner).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,$4,$5)").bind(binding).bind(tenant).bind(repository).bind(scope_type).bind(&upstream).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode,paused) VALUES($1,false,ARRAY[1,1,1],1,false,'off',true)").bind(binding).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,read_only,expires_at) VALUES($1,$2,$3,'owner',$1,$4,ARRAY['normal','internal','sensitive'],false,now()+interval '1 hour')").bind(grant).bind(binding).bind(Uuid::new_v4()).bind(&caps).execute(&pool).await.unwrap();
    serving::enable(&pool, binding, false).await.unwrap();
    let ade = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO memory_service_credentials(id,grant_id,token_hash,expires_at) VALUES($1,$2,$3,now()+interval '1 hour')").bind(Uuid::new_v4()).bind(grant).bind(crate::auth::hash_secret(&ade)).execute(&pool).await.unwrap();
    let authority = Authority::with_context(RuntimeAuthority::serving(pool.clone()));
    let (scope, fence) = authority.grant_principal(grant).await.unwrap();
    Owner {
        pool,
        authority,
        scope,
        fence,
        ade,
    }
}

impl Owner {
    pub async fn negotiate(&self) -> AuthorityCapabilities {
        let response = request(
            &self.authority,
            "/api/v1/memory/ade/negotiate",
            &self.ade,
            json!(Negotiation {
                contract_version: ADAPTER_VERSION.into(),
                scope: self.scope.clone(),
            }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        json_body(response).await
    }

    /// One adapter dispatch; returns the HTTP status and the reply or error body.
    pub async fn dispatch(
        &self,
        method: &str,
        path: &str,
        query: Option<&str>,
        body: Value,
    ) -> (StatusCode, Value) {
        let response = request(
            &self.authority,
            "/api/v1/memory/ade/dispatch",
            &self.ade,
            json!(Dispatch {
                contract_version: ADAPTER_VERSION.into(),
                request_id: Uuid::new_v4(),
                scope: self.scope.clone(),
                fence: self.fence.clone(),
                method: method.into(),
                path: path.into(),
                query: query.map(str::to_owned),
                body,
                idempotency_key: Some(Uuid::new_v4().to_string()),
                expected_revision: None,
                stream_cursor: None,
            }),
        )
        .await;
        let status = response.status();
        let body: Value = json_body(response).await;
        if status == StatusCode::OK {
            (
                StatusCode::from_u16(body["status"].as_u64().unwrap() as u16).unwrap(),
                body["body"].clone(),
            )
        } else {
            (status, body)
        }
    }
}

async fn json_body<T: serde::de::DeserializeOwned>(response: Response) -> T {
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 22)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

/// A concrete path for an advertised operation's source template.
fn concrete(source: &str) -> String {
    source
        .split('/')
        .map(|part| {
            if part.starts_with('{') {
                "mem13-probe".to_owned()
            } else {
                part.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

#[tokio::test]
async fn every_advertised_route_has_a_handler() {
    for scope_type in ["project", "global_user"] {
        let o = owner(scope_type).await;
        let operations = o.negotiate().await.operations;
        assert!(operations.contains(&"GET /api/v1/memory/health".to_owned()));
        let mut unrouted = vec![];
        for operation in &operations {
            let (method, source) = operation.split_once(' ').unwrap();
            let body = if method == "GET" {
                Value::Null
            } else {
                json!({})
            };
            let (status, reply) = o.dispatch(method, &concrete(source), None, body).await;
            eprintln!("{scope_type} {operation} -> {status} {}", reply["code"]);
            if status == StatusCode::SERVICE_UNAVAILABLE && reply["code"] == "unavailable" {
                unrouted.push(operation.clone());
            }
        }
        assert!(
            unrouted.is_empty(),
            "{scope_type}: advertised but answers unavailable: {unrouted:#?}"
        );
    }
}

#[tokio::test]
async fn withdrawn_routes_are_not_advertised_and_answer_not_offered() {
    let o = owner("project").await;
    let operations = o.negotiate().await.operations;
    for (method, source, reason) in catalog::WITHDRAWN {
        assert!(!reason.is_empty());
        assert!(
            !operations
                .iter()
                .any(|op| op.starts_with(&format!("{method} ")) && op.ends_with(source)),
            "{method} {source} is advertised"
        );
    }
    let (status, reply) = o
        .dispatch(
            "POST",
            "/api/v1/memory/health/capture-outbox",
            None,
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(reply["code"], "coverage_incomplete");
}

fn assert_health_shape(h: &Value) {
    assert!(h["state"].is_string(), "{h}");
    assert_eq!(h["enabled"], true);
    assert!(h["checked_at"].is_string());
    assert!(h["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["code"].is_string() && r["component"].is_string()));
    let components = h["components"].as_object().unwrap();
    assert!(!components.is_empty() && components.values().all(Value::is_object));
    assert_eq!(h["configuration"]["stale_after_hours"], 24);
    assert!(h["silence"]["injections_in_window"].is_i64());
    assert!(h["alarm"]["banner_snooze_hours"].is_i64());
    // EX-67: an owner who may manage content can change the alarm settings.
    assert_eq!(h["allowed_actions"], json!(["configure"]));
    assert_eq!(h["revision"], 0);
}

#[tokio::test]
async fn health_answers_the_binding_health_for_project_and_global_bindings() {
    let _heartbeats = super::tests::HEARTBEATS.lock().await;
    for scope_type in ["project", "global_user"] {
        let o = owner(scope_type).await;
        // No worker heartbeat in a fresh database: degraded, with a reason.
        let (status, h) = o
            .dispatch(
                "GET",
                "/api/v1/memory/health",
                Some("include_diagnostics=false"),
                Value::Null,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{h}");
        assert_health_shape(&h);
        assert_eq!(h["state"], "degraded");
        assert_eq!(h["components"]["traffic"]["status"], "warming_up");
        assert_eq!(h["components"]["policy"]["mode"], "learn");
        let worker = h["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["code"] == "memory_worker_offline")
            .unwrap();
        assert!(worker.get("message").is_none(), "diagnostics withheld");
        let (_, h) = o
            .dispatch(
                "GET",
                "/api/v1/memory/health",
                Some("include_diagnostics=true"),
                Value::Null,
            )
            .await;
        assert!(h["reasons"][0]["message"].is_string(), "{h}");
        // A live worker clears the reason; the corpus counts this binding.
        let worker = Uuid::new_v4();
        crate::memory::jobs::startup::beat(&o.pool, worker)
            .await
            .unwrap();
        remember(&o, "Health fact", "counted", json!({})).await;
        let (_, h) = o
            .dispatch("GET", "/api/v1/memory/health", None, Value::Null)
            .await;
        assert_health_shape(&h);
        assert_eq!(h["state"], "healthy", "{h}");
        assert_eq!(h["components"]["worker"]["status"], "healthy");
        assert_eq!(h["corpus"]["active_items"], 1);
        let (status, _) = o
            .dispatch(
                "GET",
                "/api/v1/memory/health",
                Some("verbose=1"),
                Value::Null,
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, stats) = o
            .dispatch("GET", "/api/v1/memory/stats", None, Value::Null)
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(stats["active_items"], 1);
        assert_eq!(stats["active_by_kind"]["semantic"], 1);
        assert_eq!(stats["pending_candidates"], 0);
        sqlx::query("DELETE FROM memory_runtime_heartbeats WHERE instance_id=$1")
            .bind(worker)
            .execute(&o.pool)
            .await
            .unwrap();
    }
}

/// An owner-created candidate promoted into an item, through the adapter.
pub(super) async fn remember(o: &Owner, title: &str, content: &str, extra: Value) -> String {
    let mut body = json!({
        "title": title,
        "content": content,
        "scope": {"type": o.scope.scope_type, "id": o.scope.upstream_project_id},
        "sources": [{"type": "manual", "id": "mem13-note"}],
    });
    for (k, v) in extra.as_object().unwrap() {
        body[k] = v.clone();
    }
    let (status, created) = o
        .dispatch("POST", "/api/v1/memory/candidates", None, body)
        .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = created["candidate"]["id"].as_str().unwrap();
    let (status, reviewed) = o
        .dispatch(
            "POST",
            &format!("/api/v1/memory/candidates/{id}/promote"),
            None,
            json!({"expected_revision": 1}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reviewed}");
    let (_, page) = o
        .dispatch(
            "GET",
            "/api/v1/memory/items",
            Some(&format!("query={}", title.replace(' ', "+"))),
            Value::Null,
        )
        .await;
    page["items"][0]["id"].as_str().unwrap().to_owned()
}

async fn titles(o: &Owner, query: &str) -> (StatusCode, Vec<String>) {
    let (status, page) = o
        .dispatch("GET", "/api/v1/memory/items", Some(query), Value::Null)
        .await;
    if status != StatusCode::OK {
        return (status, vec![]);
    }
    (
        status,
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["title"].as_str().unwrap().to_owned())
            .collect(),
    )
}

#[tokio::test]
async fn library_search_and_each_filter_narrow_the_list() {
    for scope_type in ["project", "global_user"] {
        let o = owner(scope_type).await;
        remember(
            &o,
            "Deploy runbook",
            "Use the blue-green switch",
            json!({"tags": ["ops"], "confidence": "confirmed"}),
        )
        .await;
        remember(
            &o,
            "Coffee order",
            "Oat flat white",
            json!({"kind": "note", "sensitivity": "internal"}),
        )
        .await;
        let both = vec!["Deploy runbook".to_owned(), "Coffee order".to_owned()];
        let (status, all) = titles(&o, "limit=50&status=active&order=created_asc").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(all, both);
        let mut newest = both.clone();
        newest.reverse();
        assert_eq!(titles(&o, "order=created_desc").await.1, newest);
        for (query, expected) in [
            ("query=BLUE-green", "Deploy runbook"),
            ("query=flat", "Coffee order"),
            ("kind=note", "Coffee order"),
            ("confidence=confirmed", "Deploy runbook"),
            ("sensitivity=internal", "Coffee order"),
            ("tag=ops", "Deploy runbook"),
            ("include_historical=true&query=coffee", "Coffee order"),
            ("offset=0&query=runbook", "Deploy runbook"),
        ] {
            assert_eq!(
                titles(&o, query).await,
                (StatusCode::OK, vec![expected.to_owned()]),
                "{scope_type} {query}"
            );
        }
        assert_eq!(titles(&o, "source=mem13-note").await.1, both);
        assert_eq!(
            titles(&o, "source=manual&query=nothing-matches").await.1,
            Vec::<String>::new()
        );
        // Paging is cursor-only; unknown parameters are invalid, not an outage.
        let (_, page) = o
            .dispatch(
                "GET",
                "/api/v1/memory/items",
                Some("limit=1&order=created_asc"),
                Value::Null,
            )
            .await;
        let cursor = page["next_cursor"].as_str().unwrap();
        let next = format!(
            "limit=1&order=created_asc&cursor={}",
            percent_encoding::utf8_percent_encode(cursor, percent_encoding::NON_ALPHANUMERIC)
        );
        assert_eq!(titles(&o, &next).await.1, vec!["Coffee order".to_owned()]);
        for bad in [
            "offset=50",
            "colour=blue",
            "order=random",
            "confidence=sure",
        ] {
            let (status, reply) = o
                .dispatch("GET", "/api/v1/memory/items", Some(bad), Value::Null)
                .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
            assert_eq!(reply["code"], "invalid_request");
        }
    }
}

#[tokio::test]
async fn items_are_listed_read_edited_and_forgotten_in_the_facade_shapes() {
    for scope_type in ["project", "global_user"] {
        let o = owner(scope_type).await;
        let id = remember(&o, "Editor", "Uses helix", json!({"tags": ["tools"]})).await;
        let (status, page) = o
            .dispatch("GET", "/api/v1/memory/items", None, Value::Null)
            .await;
        assert_eq!(status, StatusCode::OK);
        let item = &page["items"][0];
        assert_eq!(item["id"], id.as_str());
        assert_eq!(item["content"], "Uses helix");
        assert_eq!(item["scope"]["type"], scope_type);
        assert_eq!(item["scope"]["id"], o.scope.upstream_project_id.as_str());
        assert_eq!(item["is_latest"], true);
        assert_eq!(item["revision"], 1);
        // EX-65: a project memory can also be used in every project.
        let mut actions = json!(["edit", "pin", "archive", "delete"]);
        if scope_type == "project" {
            actions.as_array_mut().unwrap().push(json!("scope_promote"));
        }
        assert_eq!(item["allowed_actions"], actions);
        let (status, detail) = o
            .dispatch(
                "GET",
                &format!("/api/v1/memory/items/{id}"),
                None,
                Value::Null,
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(detail["item"]["title"], "Editor");
        // Sources come in id order; promotion adds a memory_review source.
        let manual = detail["sources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["type"] == "manual")
            .expect("the candidate's manual source");
        assert_eq!(manual["source_id"], "mem13-note");
        assert!(detail["reviews"].is_array());
        // Edit: a new version with the changed fields.
        let edit = json!({"operation": "edit", "expected_revision": 1, "title": "Editor of choice",
            "content": "Uses helix", "summary": "", "confidence": "confirmed",
            "sensitivity": "normal", "tags": ["tools", "editor"]});
        let (status, edited) = o
            .dispatch("PATCH", &format!("/api/v1/memory/items/{id}"), None, edit)
            .await;
        assert_eq!(status, StatusCode::OK, "{edited}");
        let edited = &edited["item"];
        assert_ne!(edited["id"], id.as_str());
        assert_eq!(edited["title"], "Editor of choice");
        assert_eq!(edited["confidence"], "confirmed");
        assert_eq!(edited["revision"], 2);
        let current = edited["id"].as_str().unwrap().to_owned();
        let (_, old) = o
            .dispatch(
                "GET",
                &format!("/api/v1/memory/items/{id}"),
                None,
                Value::Null,
            )
            .await;
        assert_eq!(old["item"]["is_latest"], false);
        assert_eq!(old["item"]["superseded_by_id"], current.as_str());
        assert_eq!(old["item"]["allowed_actions"], json!([]));
        let (_, history) = o
            .dispatch(
                "GET",
                &format!("/api/v1/memory/items/{current}/history"),
                None,
                Value::Null,
            )
            .await;
        assert_eq!(history["chain"].as_array().unwrap().len(), 2, "{history}");
        // EX-65: the owner's edit is listed as its write decision.
        let decisions = history["write_decisions"].as_array().unwrap();
        assert_eq!(decisions.len(), 1, "{history}");
        assert_eq!(decisions[0]["operation"], "owner_edit");
        // A stale revision and an unknown field are refused.
        let (status, _) = o
            .dispatch(
                "PATCH",
                &format!("/api/v1/memory/items/{current}"),
                None,
                json!({"operation": "pin", "expected_revision": 1, "pinned": true}),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, _) = o
            .dispatch(
                "PATCH",
                &format!("/api/v1/memory/items/{current}"),
                None,
                json!({"operation": "edit", "expected_revision": 2, "owner": "x"}),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // Pin, archive, restore, then forget.
        let mut revision = 2;
        let mut current = current;
        for (operation, fields, status) in [
            ("pin", json!({"pinned": true}), "active"),
            ("archive", json!({"status": "archived"}), "archived"),
            ("restore", json!({"status": "active"}), "active"),
        ] {
            let mut body = fields.clone();
            body["operation"] = json!(operation);
            body["expected_revision"] = json!(revision);
            let (code, reply) = o
                .dispatch(
                    "PATCH",
                    &format!("/api/v1/memory/items/{current}"),
                    None,
                    body,
                )
                .await;
            assert_eq!(code, StatusCode::OK, "{operation}: {reply}");
            assert_eq!(reply["item"]["status"], status);
            assert_eq!(reply["item"]["pinned"], true);
            revision += 1;
            current = reply["item"]["id"].as_str().unwrap().to_owned();
        }
        let (code, forgot) = o
            .dispatch(
                "PATCH",
                &format!("/api/v1/memory/items/{current}"),
                None,
                json!({"operation": "delete", "expected_revision": revision, "status": "deleted"}),
            )
            .await;
        assert_eq!(code, StatusCode::OK, "{forgot}");
        assert_eq!(forgot["item"]["status"], "deleted");
        assert_eq!(forgot["item"]["allowed_actions"], json!([]));
        let (_, page) = o
            .dispatch("GET", "/api/v1/memory/items", None, Value::Null)
            .await;
        assert_eq!(
            page["items"],
            json!([]),
            "forgotten items leave the library"
        );
    }
}
