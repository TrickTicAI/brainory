//! EX-38: the memory screens' API for the signed-in owner, and the one-time
//! ticket that signs the pages in when the ADE frames them.
use super::settings::{issue_setup_code, SettingsConfig, EMBED_VERSION};
use super::*;
use axum::body::Body;
use axum::http::Request;
use tower::ServiceExt;

const HOST: &str = "127.0.0.1:8192";
const ORIGIN: &str = "http://127.0.0.1:8192";
const ADE: &str = "http://127.0.0.1:5173";
const PASSWORD: &str = "correct horse battery";

struct Site {
    authority: Authority,
    scope: Scope,
    router: Router,
    api: Router,
    ade_token: String,
    agent_token: String,
}

async fn site(embed: Option<&str>) -> Site {
    let (authority, scope, _, ade_token, agent_token) = tests::fixture().await;
    let config = SettingsConfig::new(None, None)
        .unwrap()
        .with_embed_origins(embed)
        .unwrap();
    Site {
        router: authority.settings(config).router(),
        api: authority.clone().router(),
        authority,
        scope,
        ade_token,
        agent_token,
    }
}

fn request(method: &str, path: &str, cookie: Option<&str>, body: Option<Value>) -> Request<Body> {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, HOST);
    if method != "GET" {
        request = request
            .header(header::ORIGIN, ORIGIN)
            .header(header::CONTENT_TYPE, "application/json");
    }
    if let Some(cookie) = cookie {
        request = request.header(header::COOKIE, cookie);
    }
    request
        .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
        .unwrap()
}

fn with(mut request: Request<Body>, name: &'static str, value: &str) -> Request<Body> {
    request.headers_mut().insert(name, value.parse().unwrap());
    request
}

async fn send(router: &Router, request: Request<Body>) -> Response {
    router.clone().oneshot(request).await.unwrap()
}

async fn body(response: Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn cookie(response: &Response) -> String {
    let value = response.headers()[header::SET_COOKIE].to_str().unwrap();
    value.split(';').next().unwrap().to_owned()
}

/// The owner's password session, through the real setup route.
async fn owner(site: &Site) -> String {
    let issued = issue_setup_code(&site.authority.pool, Some(site.scope.tenant_id), false)
        .await
        .unwrap();
    let response = send(
        &site.router,
        request(
            "POST",
            "/api/settings/v1/setup",
            None,
            Some(json!({"code": issued.code, "password": PASSWORD})),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    cookie(&response)
}

/// A ticket as the ADE's server buys one.
async fn ticket(site: &Site, token: &str, origin: &str) -> Response {
    tests::request(
        &site.authority,
        "/api/v1/memory/ade/embed-ticket",
        token,
        json!({"contract_version": EMBED_VERSION, "origin": origin}),
    )
    .await
}

async fn redeem(site: &Site, ticket: &str, parent: &str, cookie: Option<&str>) -> Response {
    send(
        &site.router,
        request(
            "POST",
            "/embed/api/settings/v1/embed/session",
            cookie,
            Some(json!({"ticket": ticket, "parent_origin": parent})),
        ),
    )
    .await
}

/// Another project of the same account, with an owner grant of `actor`.
async fn second_project(site: &Site, actor: Uuid) -> Uuid {
    let pool = &site.authority.pool;
    let binding = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,'project','second-project')")
        .bind(binding).bind(site.scope.tenant_id).bind(Uuid::new_v4()).execute(pool).await.unwrap();
    let grant = Uuid::new_v4();
    sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,expires_at) VALUES($1,$2,$3,'owner',$1,ARRAY['memory.inspect'],ARRAY['normal'],now()+interval '1 hour')")
        .bind(grant).bind(binding).bind(actor).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode) VALUES($1,true,ARRAY[1,1,1],1,true,'read_only')")
        .bind(binding).execute(pool).await.unwrap();
    binding
}

fn listed(reply: &Value) -> Vec<String> {
    reply["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["scope"]["binding_id"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn signed_in_owner_reaches_the_memory_screens_and_nobody_else() {
    let site = site(None).await;
    let session = owner(&site).await;
    let binding = site.scope.binding_id.to_string();
    let bound = |request| with(request, "x-memory-binding", &binding);

    // Without the session nothing answers, whatever else is sent.
    for path in ["/api/memory/v1/bindings", "/api/memory/v1/items"] {
        let anonymous = send(&site.router, bound(request("GET", path, None, None))).await;
        assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED, "{path}");
        assert_eq!(body(anonymous).await["code"], "sign_in_required");
        for bearer in [&site.ade_token, &site.agent_token] {
            let with_bearer = with(
                bound(request("GET", path, None, None)),
                "authorization",
                &format!("Bearer {bearer}"),
            );
            assert_eq!(
                send(&site.router, with_bearer).await.status(),
                StatusCode::UNAUTHORIZED
            );
        }
    }

    // The account's projects, with no credential in the answer.
    let other = second_project(&site, Uuid::new_v4()).await;
    let reply = send(
        &site.router,
        request("GET", "/api/memory/v1/bindings", Some(&session), None),
    )
    .await;
    assert_eq!(reply.status(), StatusCode::OK);
    assert_eq!(reply.headers()[header::CACHE_CONTROL], "no-store");
    let reply = body(reply).await;
    let mut projects = listed(&reply);
    projects.sort();
    let mut expected = vec![binding.clone(), other.to_string()];
    expected.sort();
    assert_eq!(projects, expected);
    let text = reply.to_string();
    assert!(!text.contains("token") && !text.contains("credential_id"));

    // What this account may do on one project: the service's own list.
    let capabilities = send(
        &site.router,
        bound(request(
            "GET",
            "/api/memory/v1/controls/capabilities",
            Some(&session),
            None,
        )),
    )
    .await;
    assert_eq!(capabilities.status(), StatusCode::OK);
    let capabilities = body(capabilities).await;
    assert_eq!(capabilities["contract_version"], FACADE_VERSION);
    assert_eq!(capabilities["scope"]["binding_id"], binding);
    // EX-65: no computer is connected, so the server's own gates are all of it.
    assert_eq!(capabilities["coverage_complete"], true);
    assert!(capabilities["state"]
        .as_str()
        .unwrap()
        .starts_with("No computers"));
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let expires = capabilities["expires_at"].as_i64().unwrap();
    assert!(expires > now && expires <= now + 31);
    let operations: Vec<&str> = capabilities["operations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|operation| operation.as_str().unwrap())
        .collect();
    assert!(operations.contains(&"GET /api/v1/memory/items"));
    // A route this service withdrew is not offered, and asking anyway is a
    // plain "not offered", never an outage.
    assert!(!operations.contains(&"GET /api/memory/v1/receipts/{id}"));
    let withdrawn = send(
        &site.router,
        bound(request(
            "GET",
            "/api/memory/v1/receipts/00000000-0000-0000-0000-000000000000",
            Some(&session),
            None,
        )),
    )
    .await;
    assert_eq!(withdrawn.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body(withdrawn).await["code"], "coverage_incomplete");

    // A screen's read runs through the same dispatch as the agent listener.
    let items = send(
        &site.router,
        bound(request("GET", "/api/memory/v1/items", Some(&session), None)),
    )
    .await;
    assert_eq!(items.status(), StatusCode::OK);
    assert!(items.headers().contains_key("x-memory-request-id"));
    assert!(body(items).await["items"].is_array());

    // The project is named by id and must be this account's.
    let unnamed = send(
        &site.router,
        request("GET", "/api/memory/v1/items", Some(&session), None),
    )
    .await;
    assert_eq!(unnamed.status(), StatusCode::BAD_REQUEST);
    let foreign = {
        let pool = &site.authority.pool;
        let user: Uuid = sqlx::query_scalar(
            "INSERT INTO users(display_name) VALUES('another owner') RETURNING id",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        let (account, binding) = (Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES($1,$2,$3,'another-owner')")
            .bind(account).bind(user).bind(site.scope.authority_id).execute(pool).await.unwrap();
        sqlx::query("INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id) VALUES($1,$2,$3,'project','foreign')")
            .bind(binding).bind(account).bind(Uuid::new_v4()).execute(pool).await.unwrap();
        sqlx::query("INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,credential_id,capabilities,sensitivities,expires_at) VALUES($1,$2,$3,'owner',$1,ARRAY['memory.inspect'],ARRAY['normal'],now()+interval '1 hour')")
            .bind(Uuid::new_v4()).bind(binding).bind(Uuid::new_v4()).execute(pool).await.unwrap();
        sqlx::query("INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,restore_ready,mode) VALUES($1,true,ARRAY[1,1,1],1,true,'read_only')")
            .bind(binding).execute(pool).await.unwrap();
        binding
    };
    for id in [foreign.to_string(), Uuid::new_v4().to_string()] {
        let response = send(
            &site.router,
            with(
                request("GET", "/api/memory/v1/items", Some(&session), None),
                "x-memory-binding",
                &id,
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    // A change names the policy the page decided on; another site cannot send one.
    let change = |epochs: Option<&str>| {
        let mut request = bound(request(
            "POST",
            "/api/memory/v1/candidates",
            Some(&session),
            Some(json!({"content": "fixture", "kind": "semantic"})),
        ));
        request
            .headers_mut()
            .insert("idempotency-key", "memory-pages-test".parse().unwrap());
        match epochs {
            Some(epochs) => with(request, "x-memory-policy-epochs", epochs),
            None => request,
        }
    };
    assert_eq!(
        send(&site.router, change(None)).await.status(),
        StatusCode::BAD_REQUEST
    );
    let stale = send(&site.router, change(Some("[1,1,2]"))).await;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    assert_eq!(body(stale).await["code"], "policy_changed");
    // This fixture's grant is read-only: the engine's own refusal, not ours.
    let refused = send(&site.router, change(Some("[1,1,1]"))).await;
    assert!(
        !matches!(
            refused.status(),
            StatusCode::OK | StatusCode::CREATED | StatusCode::BAD_REQUEST | StatusCode::CONFLICT
        ),
        "{}",
        refused.status()
    );
    let mut elsewhere = change(Some("[1,1,1]"));
    elsewhere
        .headers_mut()
        .insert(header::ORIGIN, "https://elsewhere.example".parse().unwrap());
    let elsewhere = send(&site.router, elsewhere).await;
    assert_eq!(elsewhere.status(), StatusCode::FORBIDDEN);
    assert_eq!(body(elsewhere).await["code"], "origin_denied");

    // The session still opens nothing on the agent listener.
    let on_api = send(
        &site.api,
        bound(request("GET", "/api/memory/v1/items", Some(&session), None)),
    )
    .await;
    assert_eq!(on_api.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn pages_cannot_be_framed_unless_an_ade_address_is_named() {
    let off = site(None).await;
    for path in [
        "/embed/",
        "/embed/api/settings/v1/session",
        "/embed/api/memory/v1/bindings",
    ] {
        let response = send(&off.router, request("GET", path, None, None)).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        let policy = response.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap();
        assert!(policy.contains("frame-ancestors 'none'"));
        assert_eq!(response.headers()[header::X_FRAME_OPTIONS], "DENY");
    }
    // A ticket bought anyway is worth nothing while embedding is off.
    let bought = ticket(&off, &off.ade_token, ADE).await;
    assert_eq!(bought.status(), StatusCode::OK);
    let bought = body(bought).await;
    let refused = redeem(&off, bought["ticket"].as_str().unwrap(), ADE, None).await;
    assert_eq!(refused.status(), StatusCode::NOT_FOUND);
    assert_eq!(body(refused).await["code"], "embed_disabled");

    let on = site(Some(ADE)).await;
    let framed = send(&on.router, request("GET", "/embed/", None, None)).await;
    assert_eq!(framed.status(), StatusCode::OK);
    let policy = framed.headers()[header::CONTENT_SECURITY_POLICY]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(policy.contains(&format!("frame-ancestors {ADE}")));
    assert!(policy.contains("script-src 'self';") && !policy.contains("unsafe"));
    assert!(!framed.headers().contains_key(header::X_FRAME_OPTIONS));
    let page = axum::body::to_bytes(framed.into_body(), 65536)
        .await
        .unwrap();
    // The same page, and the files it loads resolve under /embed/.
    let own = send(&on.router, request("GET", "/", None, None)).await;
    assert!(own.headers()[header::CONTENT_SECURITY_POLICY]
        .to_str()
        .unwrap()
        .contains("frame-ancestors 'none'"));
    assert_eq!(own.headers()[header::X_FRAME_OPTIONS], "DENY");
    let own = axum::body::to_bytes(own.into_body(), 65536).await.unwrap();
    assert_eq!(page, own);
    let script = String::from_utf8(page.to_vec())
        .unwrap()
        .split('"')
        .find_map(|part| part.strip_prefix("./assets/").map(str::to_owned))
        .unwrap();
    let asset = send(
        &on.router,
        request("GET", &format!("/embed/assets/{script}"), None, None),
    )
    .await;
    assert_eq!(asset.status(), StatusCode::OK);
    // `/embed` without the slash is not a page: its addresses would leave it.
    let bare = send(&on.router, request("GET", "/embed", None, None)).await;
    assert_eq!(bare.status(), StatusCode::NOT_FOUND);
    // The API under /embed/ may not be framed by anyone else either, and the
    // owner's own API keeps refusing every frame.
    let api = send(
        &on.router,
        request("GET", "/api/settings/v1/session", None, None),
    )
    .await;
    assert_eq!(api.headers()[header::X_FRAME_OPTIONS], "DENY");

    for origins in [
        "http://ade.example",
        "https://ade.example/path",
        "ade.example",
        ORIGIN,
    ] {
        assert!(
            SettingsConfig::new(None, None)
                .unwrap()
                .with_embed_origins(Some(origins))
                .is_err(),
            "{origins}"
        );
    }
}

#[tokio::test]
async fn ade_ticket_signs_the_framed_pages_in_once_with_the_ade_standing() {
    let site = site(Some(ADE)).await;
    let pool = &site.authority.pool;
    let owner_session = owner(&site).await;
    // A second project the account owns through another actor: the owner sees
    // it, the ADE's standing does not reach it.
    let other = second_project(&site, Uuid::new_v4()).await;

    // Only an ADE service credential buys a ticket, for a well-formed origin.
    assert_eq!(
        ticket(&site, &site.agent_token, ADE).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        ticket(&site, "not-a-credential", ADE).await.status(),
        StatusCode::FORBIDDEN
    );
    for origin in ["http://ade.example", "https://ade.example/x", ""] {
        assert_eq!(
            ticket(&site, &site.ade_token, origin).await.status(),
            StatusCode::BAD_REQUEST,
            "{origin}"
        );
    }
    let wrong_version = tests::request(
        &site.authority,
        "/api/v1/memory/ade/embed-ticket",
        &site.ade_token,
        json!({"contract_version": "tricktic.memory.embed.v0", "origin": ADE}),
    )
    .await;
    assert_eq!(wrong_version.status(), StatusCode::BAD_REQUEST);
    // The settings listener sells none.
    let on_site = send(
        &site.router,
        with(
            request(
                "POST",
                "/api/v1/memory/ade/embed-ticket",
                Some(&owner_session),
                Some(json!({"contract_version": EMBED_VERSION, "origin": ADE})),
            ),
            "authorization",
            &format!("Bearer {}", site.ade_token),
        ),
    )
    .await;
    assert!(matches!(
        on_site.status(),
        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
    ));

    let buy = || async {
        let bought = ticket(&site, &site.ade_token, ADE).await;
        assert_eq!(bought.status(), StatusCode::OK);
        let bought = body(bought).await;
        assert_eq!(bought["contract_version"], EMBED_VERSION);
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let expires = bought["expires_at"].as_i64().unwrap();
        assert!(expires > now && expires <= now + 61);
        bought["ticket"].as_str().unwrap().to_owned()
    };
    let first = buy().await;
    assert_eq!(first.len(), 64);
    // Stored only as a hash.
    let stored: Vec<String> =
        sqlx::query_scalar("SELECT ticket_hash FROM memory_settings_embed_tickets")
            .fetch_all(pool)
            .await
            .unwrap();
    assert!(!stored.is_empty() && !stored.contains(&first));

    // Shown from the wrong page it is refused, and it is spent.
    let wrong_page = redeem(&site, &first, "https://elsewhere.example", None).await;
    assert_eq!(wrong_page.status(), StatusCode::FORBIDDEN);
    assert_eq!(body(wrong_page).await["code"], "embed_refused");
    assert_eq!(
        redeem(&site, &first, ADE, None).await.status(),
        StatusCode::FORBIDDEN
    );
    for nonsense in [String::new(), "zz".into(), "g".repeat(64), "0".repeat(64)] {
        assert_eq!(
            redeem(&site, &nonsense, ADE, None).await.status(),
            StatusCode::FORBIDDEN
        );
    }
    // An expired ticket is refused.
    let late = buy().await;
    sqlx::query("UPDATE memory_settings_embed_tickets SET expires_at=clock_timestamp()-interval '1 second' WHERE used_at IS NULL")
        .execute(pool).await.unwrap();
    assert_eq!(
        redeem(&site, &late, ADE, None).await.status(),
        StatusCode::FORBIDDEN
    );
    // Another site cannot spend one for the frame.
    let stolen = buy().await;
    let mut cross = request(
        "POST",
        "/embed/api/settings/v1/embed/session",
        None,
        Some(json!({"ticket": stolen, "parent_origin": ADE})),
    );
    cross
        .headers_mut()
        .insert(header::ORIGIN, ADE.parse().unwrap());
    let cross = send(&site.router, cross).await;
    assert_eq!(cross.status(), StatusCode::FORBIDDEN);
    assert_eq!(body(cross).await["code"], "origin_denied");

    // The real handoff: one use, a cookie scripts cannot read, for /embed/ only.
    let good = buy().await;
    let signed = redeem(&site, &good, ADE, None).await;
    assert_eq!(signed.status(), StatusCode::OK);
    let set_cookie = signed.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .to_owned();
    let parts: Vec<&str> = set_cookie.split("; ").collect();
    assert!(parts[0].starts_with("tm-embed="));
    for part in ["Path=/embed/", "HttpOnly", "SameSite=Strict", "Max-Age=900"] {
        assert!(parts.contains(&part), "{part}");
    }
    let session = cookie(&signed);
    let token = session.trim_start_matches("tm-embed=").to_owned();
    let view = body(signed).await;
    assert_eq!(view["signed_in"], true);
    assert_eq!(view["embedded"], true);
    assert_eq!(view["manage_models"], false);
    assert!(!view.to_string().contains(&token));
    let hash: String = sqlx::query_scalar("SELECT token_hash FROM memory_settings_embed_sessions")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_ne!(hash, token);
    assert_eq!(
        redeem(&site, &good, ADE, None).await.status(),
        StatusCode::FORBIDDEN
    );

    // It reaches the ADE actor's project and no other.
    let projects = send(
        &site.router,
        request("GET", "/embed/api/memory/v1/bindings", Some(&session), None),
    )
    .await;
    assert_eq!(projects.status(), StatusCode::OK);
    assert_eq!(
        listed(&body(projects).await),
        vec![site.scope.binding_id.to_string()]
    );
    let items = |binding: Uuid| {
        with(
            request("GET", "/embed/api/memory/v1/items", Some(&session), None),
            "x-memory-binding",
            &binding.to_string(),
        )
    };
    assert_eq!(
        send(&site.router, items(site.scope.binding_id))
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        send(&site.router, items(other)).await.status(),
        StatusCode::NOT_FOUND
    );
    // The owner's own session lists both.
    let all = send(
        &site.router,
        request("GET", "/api/memory/v1/bindings", Some(&owner_session), None),
    )
    .await;
    assert_eq!(listed(&body(all).await).len(), 2);

    // The two sign-ins never stand in for each other.
    for (path, cookie) in [
        ("/api/memory/v1/bindings", &session),
        ("/api/settings/v1/account", &session),
        ("/embed/api/memory/v1/bindings", &owner_session),
        ("/embed/api/settings/v1/overview", &owner_session),
    ] {
        let response = send(&site.router, request("GET", path, Some(cookie), None)).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
    }
    let as_owner_cookie = format!("tm-settings={token}");
    assert_eq!(
        send(
            &site.router,
            request(
                "GET",
                "/api/settings/v1/account",
                Some(&as_owner_cookie),
                None
            )
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    // Nor is it an agent, host or service credential.
    let mut bearer = HeaderMap::new();
    bearer.insert(
        header::AUTHORIZATION,
        format!("Bearer {token}").parse().unwrap(),
    );
    assert!(site.authority.principal(&bearer, false).await.is_err());
    assert!(site.authority.principal(&bearer, true).await.is_err());

    // This ADE standing may not manage models, and has no password routes.
    let models = send(
        &site.router,
        request(
            "GET",
            "/embed/api/settings/v1/overview",
            Some(&session),
            None,
        ),
    )
    .await;
    assert_eq!(models.status(), StatusCode::FORBIDDEN);
    assert_eq!(body(models).await["code"], "capability_denied");
    for path in [
        "/embed/api/settings/v1/password",
        "/embed/api/settings/v1/setup",
        "/embed/api/settings/v1/sign-in",
    ] {
        let response = send(
            &site.router,
            request(
                "POST",
                path,
                Some(&session),
                Some(json!({"password": PASSWORD})),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
    let state = send(
        &site.router,
        request(
            "GET",
            "/embed/api/settings/v1/session",
            Some(&session),
            None,
        ),
    )
    .await;
    assert_eq!(body(state).await["signed_in"], true);

    // A renewal replaces this frame's session.
    let next = buy().await;
    let renewed = redeem(&site, &next, ADE, Some(&session)).await;
    assert_eq!(renewed.status(), StatusCode::OK);
    let renewed = cookie(&renewed);
    let bindings = |cookie: String| {
        let router = site.router.clone();
        async move {
            send(
                &router,
                request("GET", "/embed/api/memory/v1/bindings", Some(&cookie), None),
            )
            .await
            .status()
        }
    };
    assert_eq!(bindings(session.clone()).await, StatusCode::UNAUTHORIZED);
    assert_eq!(bindings(renewed.clone()).await, StatusCode::OK);

    // It ends when the ADE's grant does, with time, and on sign-out.
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=clock_timestamp() WHERE actor_id=$1")
        .bind(site.scope.actor_id)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(bindings(renewed.clone()).await, StatusCode::UNAUTHORIZED);
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=NULL WHERE actor_id=$1")
        .bind(site.scope.actor_id)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(bindings(renewed.clone()).await, StatusCode::OK);
    sqlx::query("UPDATE memory_settings_embed_sessions SET expires_at=clock_timestamp()-interval '1 second' WHERE revoked_at IS NULL")
        .execute(pool).await.unwrap();
    assert_eq!(bindings(renewed.clone()).await, StatusCode::UNAUTHORIZED);
    sqlx::query("UPDATE memory_settings_embed_sessions SET expires_at=clock_timestamp()+interval '5 minutes' WHERE revoked_at IS NULL")
        .execute(pool).await.unwrap();
    let out = send(
        &site.router,
        request(
            "POST",
            "/embed/api/settings/v1/sign-out",
            Some(&renewed),
            None,
        ),
    )
    .await;
    assert_eq!(out.status(), StatusCode::NO_CONTENT);
    assert!(out.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .contains("Max-Age=0"));
    assert_eq!(bindings(renewed).await, StatusCode::UNAUTHORIZED);
    // The owner's own session was never touched.
    let still = send(
        &site.router,
        request(
            "GET",
            "/api/settings/v1/account",
            Some(&owner_session),
            None,
        ),
    )
    .await;
    assert_eq!(still.status(), StatusCode::OK);
}

#[tokio::test]
async fn https_site_gives_the_frame_a_partitioned_secure_cookie() {
    let (authority, ..) = tests::fixture().await;
    let ade = "https://ade.example.ts.net";
    let config = SettingsConfig::new(None, Some("https://memory.example.ts.net"))
        .unwrap()
        .with_embed_origins(Some(ade))
        .unwrap();
    let router = authority.clone().settings(config).router();
    let bought: (Uuid, Uuid) = sqlx::query_as(
        "SELECT b.account_id,g.actor_id FROM memory_facade_grants g JOIN memory_facade_bindings b ON b.id=g.binding_id WHERE g.actor_kind='owner' LIMIT 1",
    )
    .fetch_one(&authority.pool)
    .await
    .unwrap();
    let ticket = "c".repeat(64);
    sqlx::query("INSERT INTO memory_settings_embed_tickets(id,account_id,actor_id,embed_origin,ticket_hash,expires_at) VALUES($1,$2,$3,$4,$5,clock_timestamp()+interval '1 minute')")
        .bind(Uuid::new_v4()).bind(bought.0).bind(bought.1).bind(ade)
        .bind(crate::auth::hash_settings_secret("embed-ticket", &ticket))
        .execute(&authority.pool).await.unwrap();
    let request = Request::builder()
        .method("POST")
        .uri("/embed/api/settings/v1/embed/session")
        .header(header::HOST, "memory.example.ts.net")
        .header(header::ORIGIN, "https://memory.example.ts.net")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"ticket": ticket, "parent_origin": ade}).to_string(),
        ))
        .unwrap();
    let response = send(&router, request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let set_cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
    let parts: Vec<&str> = set_cookie.split("; ").collect();
    assert!(parts[0].starts_with("__Secure-tm-embed="));
    for part in [
        "Path=/embed/",
        "HttpOnly",
        "Secure",
        "SameSite=None",
        "Partitioned",
    ] {
        assert!(parts.contains(&part), "{part}");
    }
    assert!(response.headers()[header::CONTENT_SECURITY_POLICY]
        .to_str()
        .unwrap()
        .contains(&format!("frame-ancestors {ade}")));
}

#[tokio::test]
async fn signed_in_quality_controls_and_scorecard_use_owner_session_only() {
    let site = site(None).await;
    let session = owner(&site).await;
    let binding = site.scope.binding_id.to_string();
    let bound = |r| with(r, "x-memory-binding", &binding);
    let path = "/api/memory/v1/quality/causal-ab";
    for session in [None, Some(site.agent_token.as_str())] {
        assert_eq!(
            send(&site.router, bound(request("GET", path, session, None)))
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    // This fixture starts with inspection only. Grant this owner the specific
    // management capability before exercising the signed-in write route.
    sqlx::query("UPDATE memory_facade_grants SET capabilities=array_append(capabilities,'memory.manage_content'),read_only=false,revision=revision+1 WHERE binding_id=$1 AND actor_kind='owner'")
        .bind(site.scope.binding_id).execute(&site.authority.pool).await.unwrap();
    let change = bound(request(
        "POST",
        path,
        Some(&session),
        Some(json!({"enabled":true,"holdout_share":0.2,"account_default":true})),
    ));
    let response = send(
        &site.router,
        with(
            with(change, "x-memory-policy-epochs", "[1,1,1]"),
            "idempotency-key",
            "mem56-default",
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await["account_default"]["enabled"], true);
    let score = send(
        &site.router,
        bound(request(
            "GET",
            "/api/memory/v1/scorecard/report",
            Some(&session),
            None,
        )),
    )
    .await;
    assert_eq!(score.status(), StatusCode::OK);
    assert_eq!(
        body(score).await["contract_version"],
        "memory.scorecard-report/v1"
    );
}

#[path = "../quality/grader_route_tests.rs"]
mod grader_route_tests;
