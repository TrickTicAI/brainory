use super::settings::{issue_setup_code, SettingsConfig, DEFAULT_LISTEN};
use super::*;
use axum::body::Body;
use axum::http::Request;
use tower::ServiceExt;

pub(super) const HOST: &str = "127.0.0.1:8192";
pub(super) const ORIGIN: &str = "http://127.0.0.1:8192";
pub(super) const PASSWORD: &str = "correct horse battery";

struct Site {
    authority: Authority,
    account: Uuid,
    router: Router,
    ade_token: String,
    agent_token: String,
}

async fn site() -> Site {
    let (authority, scope, _, ade_token, agent_token) = tests::fixture().await;
    let router = authority
        .settings(SettingsConfig::new(None, None).unwrap())
        .router();
    Site {
        authority,
        account: scope.tenant_id,
        router,
        ade_token,
        agent_token,
    }
}

pub(super) fn get(path: &str, cookie: Option<&str>) -> Request<Body> {
    let mut request = Request::builder().uri(path).header(header::HOST, HOST);
    if let Some(cookie) = cookie {
        request = request.header(header::COOKIE, cookie);
    }
    request.body(Body::empty()).unwrap()
}

pub(super) fn post(path: &str, cookie: Option<&str>, body: Value) -> Request<Body> {
    let mut request = Request::builder()
        .method("POST")
        .uri(path)
        .header(header::HOST, HOST)
        .header(header::ORIGIN, ORIGIN)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(cookie) = cookie {
        request = request.header(header::COOKIE, cookie);
    }
    request.body(Body::from(body.to_string())).unwrap()
}

pub(super) async fn send(router: &Router, request: Request<Body>) -> Response {
    router.clone().oneshot(request).await.unwrap()
}

pub(super) async fn body(response: Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), 65536)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

/// The `name=value` pair a browser would send back.
pub(super) fn cookie(response: &Response) -> String {
    let value = response.headers()[header::SET_COOKIE].to_str().unwrap();
    value.split(';').next().unwrap().to_owned()
}

async fn sign_in(site: &Site, password: &str) -> Response {
    send(
        &site.router,
        post(
            "/api/settings/v1/sign-in",
            None,
            json!({"password": password, "account": site.account}),
        ),
    )
    .await
}

/// First password through the real setup route; returns the session cookie.
async fn set_password(site: &Site) -> String {
    let issued = issue_setup_code(&site.authority.pool, Some(site.account), false)
        .await
        .unwrap();
    let response = send(
        &site.router,
        post(
            "/api/settings/v1/setup",
            None,
            json!({"code": issued.code, "password": PASSWORD}),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    cookie(&response)
}

async fn signed_in(site: &Site, cookie: &str) -> StatusCode {
    send(&site.router, get("/api/settings/v1/account", Some(cookie)))
        .await
        .status()
}

#[tokio::test]
async fn setup_code_sets_the_first_password_once_and_expires() {
    let site = site().await;
    let pool = &site.authority.pool;
    let setup = |code: &str, password: &str| json!({"code": code.to_owned(), "password": password});

    // No password yet: nobody can sign in, and there is no default password.
    for guess in ["", "password", "admin", PASSWORD] {
        assert_eq!(
            sign_in(&site, guess).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }
    let issued = issue_setup_code(pool, Some(site.account), false)
        .await
        .unwrap();
    assert_eq!(issued.account_id, site.account);
    assert_eq!(issued.code.len(), 29);
    let stored: String = sqlx::query_scalar(
        "SELECT code_hash FROM memory_settings_setup_codes WHERE account_id=$1 AND used_at IS NULL",
    )
    .bind(site.account)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(!stored.contains(&issued.code));

    let wrong = send(
        &site.router,
        post(
            "/api/settings/v1/setup",
            None,
            setup("AAAAA-AAAAA-AAAAA-AAAAA-AAAAA", PASSWORD),
        ),
    )
    .await;
    assert_eq!(wrong.status(), StatusCode::FORBIDDEN);
    let weak = send(
        &site.router,
        post("/api/settings/v1/setup", None, setup(&issued.code, "short")),
    )
    .await;
    assert_eq!(weak.status(), StatusCode::BAD_REQUEST);

    // A newer code replaces the older one.
    let newer = issue_setup_code(pool, Some(site.account), false)
        .await
        .unwrap();
    let replaced = send(
        &site.router,
        post(
            "/api/settings/v1/setup",
            None,
            setup(&issued.code, PASSWORD),
        ),
    )
    .await;
    assert_eq!(replaced.status(), StatusCode::FORBIDDEN);

    // An expired code is refused.
    sqlx::query("UPDATE memory_settings_setup_codes SET expires_at=clock_timestamp()-interval '1 second' WHERE account_id=$1 AND used_at IS NULL")
        .bind(site.account).execute(pool).await.unwrap();
    let expired = send(
        &site.router,
        post("/api/settings/v1/setup", None, setup(&newer.code, PASSWORD)),
    )
    .await;
    assert_eq!(expired.status(), StatusCode::FORBIDDEN);
    sqlx::query("UPDATE memory_settings_setup_codes SET expires_at=clock_timestamp()+interval '5 minutes' WHERE account_id=$1 AND used_at IS NULL")
        .bind(site.account).execute(pool).await.unwrap();

    // Typed by hand: lower case and no dashes are the same code.
    let typed = newer.code.replace('-', " ").to_lowercase();
    let done = send(
        &site.router,
        post("/api/settings/v1/setup", None, setup(&typed, PASSWORD)),
    )
    .await;
    assert_eq!(done.status(), StatusCode::OK);
    let set_cookie = done.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(set_cookie.starts_with("tm-settings="));
    for attribute in ["HttpOnly", "SameSite=Strict", "Path=/", "Max-Age=43200"] {
        assert!(set_cookie.split("; ").any(|part| part == attribute));
    }
    assert_eq!(body(done).await["account_id"], json!(site.account));

    // Stored only as a salted Argon2id hash; the session token only as a hash.
    let hash: String =
        sqlx::query_scalar("SELECT password_hash FROM memory_settings_owners WHERE account_id=$1")
            .bind(site.account)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(hash.starts_with("$argon2id$v=19$"));
    assert!(!hash.contains(PASSWORD));
    let token = set_cookie
        .split(';')
        .next()
        .unwrap()
        .trim_start_matches("tm-settings=");
    let token_hash: String =
        sqlx::query_scalar("SELECT token_hash FROM memory_settings_sessions WHERE account_id=$1")
            .bind(site.account)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_ne!(token_hash, token);

    // The used code is dead, and so is setup itself once a password exists:
    // even a fresh, valid code row is refused, and the command will not issue one.
    let reused = send(
        &site.router,
        post(
            "/api/settings/v1/setup",
            None,
            setup(&newer.code, "another long password"),
        ),
    )
    .await;
    assert_eq!(reused.status(), StatusCode::FORBIDDEN);
    assert!(issue_setup_code(pool, Some(site.account), false)
        .await
        .is_err());
    sqlx::query(
        "UPDATE memory_settings_setup_codes SET used_at=NULL WHERE account_id=$1 AND code_hash=$2",
    )
    .bind(site.account)
    .bind(crate::auth::hash_settings_secret(
        "setup-code",
        &newer.code.replace('-', ""),
    ))
    .execute(pool)
    .await
    .unwrap();
    let after_password = send(
        &site.router,
        post(
            "/api/settings/v1/setup",
            None,
            setup(&newer.code, "another long password"),
        ),
    )
    .await;
    assert_eq!(after_password.status(), StatusCode::FORBIDDEN);
    assert_eq!(sign_in(&site, PASSWORD).await.status(), StatusCode::OK);

    // Recovery: the operator command removes the password and every session.
    let session = cookie(&sign_in(&site, PASSWORD).await);
    assert_eq!(signed_in(&site, &session).await, StatusCode::OK);
    let recovery = issue_setup_code(pool, Some(site.account), true)
        .await
        .unwrap();
    assert_eq!(signed_in(&site, &session).await, StatusCode::UNAUTHORIZED);
    assert_eq!(
        sign_in(&site, PASSWORD).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let recovered = send(
        &site.router,
        post(
            "/api/settings/v1/setup",
            None,
            setup(&recovery.code, "a brand new password"),
        ),
    )
    .await;
    assert_eq!(recovered.status(), StatusCode::OK);
}

#[tokio::test]
async fn wrong_passwords_lock_the_account_for_a_while() {
    let site = site().await;
    let pool = &site.authority.pool;
    set_password(&site).await;
    let ok = sign_in(&site, PASSWORD).await;
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(ok.headers()[header::CACHE_CONTROL], "no-store");

    let wrong = sign_in(&site, "not the password").await;
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);
    assert!(wrong.headers().get(header::SET_COOKIE).is_none());
    assert_eq!(body(wrong).await["code"], "invalid_credentials");
    // A success clears the count.
    assert_eq!(sign_in(&site, PASSWORD).await.status(), StatusCode::OK);

    for _ in 0..5 {
        assert_eq!(
            sign_in(&site, "not the password").await.status(),
            StatusCode::UNAUTHORIZED
        );
    }
    // Locked: the right password is refused too.
    let locked = sign_in(&site, PASSWORD).await;
    assert_eq!(locked.status(), StatusCode::TOO_MANY_REQUESTS);
    let wait: i64 = locked.headers()[header::RETRY_AFTER]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=900).contains(&wait));
    assert_eq!(body(locked).await["code"], "too_many_attempts");

    sqlx::query("UPDATE memory_settings_owners SET locked_until=clock_timestamp()-interval '1 second' WHERE account_id=$1")
        .bind(site.account).execute(pool).await.unwrap();
    assert_eq!(sign_in(&site, PASSWORD).await.status(), StatusCode::OK);

    // Old failures outside the window do not count toward a lock.
    for _ in 0..4 {
        sign_in(&site, "not the password").await;
    }
    sqlx::query("UPDATE memory_settings_owners SET failed_since=clock_timestamp()-interval '16 minutes' WHERE account_id=$1")
        .bind(site.account).execute(pool).await.unwrap();
    sign_in(&site, "not the password").await;
    assert_eq!(sign_in(&site, PASSWORD).await.status(), StatusCode::OK);

    // An unknown account answers exactly like a wrong password.
    let unknown = send(
        &site.router,
        post(
            "/api/settings/v1/sign-in",
            None,
            json!({"password": PASSWORD, "account": Uuid::new_v4()}),
        ),
    )
    .await;
    assert_eq!(unknown.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(body(unknown).await["code"], "invalid_credentials");
}

#[tokio::test]
async fn sessions_expire_go_idle_sign_out_and_end_on_password_change() {
    let site = site().await;
    let pool = &site.authority.pool;
    let first = set_password(&site).await;

    let view = send(&site.router, get("/api/settings/v1/session", Some(&first))).await;
    assert_eq!(view.status(), StatusCode::OK);
    let view = body(view).await;
    assert_eq!(view["signed_in"], true);
    assert_eq!(view["account_id"], json!(site.account));
    assert_eq!(view["owner"], "fixture-owner");
    let anonymous = send(&site.router, get("/api/settings/v1/session", None)).await;
    assert_eq!(body(anonymous).await["signed_in"], false);
    assert_eq!(
        send(&site.router, get("/api/settings/v1/account", None))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // Expiry.
    sqlx::query("UPDATE memory_settings_sessions SET expires_at=clock_timestamp()-interval '1 second' WHERE account_id=$1")
        .bind(site.account).execute(pool).await.unwrap();
    assert_eq!(signed_in(&site, &first).await, StatusCode::UNAUTHORIZED);

    // Idle timeout.
    let idle = cookie(&sign_in(&site, PASSWORD).await);
    assert_eq!(signed_in(&site, &idle).await, StatusCode::OK);
    sqlx::query("UPDATE memory_settings_sessions SET last_seen_at=clock_timestamp()-interval '121 minutes' WHERE account_id=$1")
        .bind(site.account).execute(pool).await.unwrap();
    assert_eq!(signed_in(&site, &idle).await, StatusCode::UNAUTHORIZED);

    // Sign-out ends that session only.
    let kept = cookie(&sign_in(&site, PASSWORD).await);
    let left = cookie(&sign_in(&site, PASSWORD).await);
    let out = send(
        &site.router,
        post("/api/settings/v1/sign-out", Some(&left), json!({})),
    )
    .await;
    assert_eq!(out.status(), StatusCode::NO_CONTENT);
    assert!(out.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .contains("Max-Age=0"));
    assert_eq!(signed_in(&site, &left).await, StatusCode::UNAUTHORIZED);
    assert_eq!(signed_in(&site, &kept).await, StatusCode::OK);

    // Password change needs a session and the current password.
    let change =
        |current: &str, new: &str| json!({"current_password": current, "new_password": new});
    let new_password = "a different long password";
    assert_eq!(
        send(
            &site.router,
            post(
                "/api/settings/v1/password",
                None,
                change(PASSWORD, new_password)
            )
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send(
            &site.router,
            post(
                "/api/settings/v1/password",
                Some(&kept),
                change("not the password", new_password)
            )
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send(
            &site.router,
            post(
                "/api/settings/v1/password",
                Some(&kept),
                change(PASSWORD, "short")
            )
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    let other = cookie(&sign_in(&site, PASSWORD).await);
    let changed = send(
        &site.router,
        post(
            "/api/settings/v1/password",
            Some(&kept),
            change(PASSWORD, new_password),
        ),
    )
    .await;
    assert_eq!(changed.status(), StatusCode::OK);
    let fresh = cookie(&changed);
    // Every earlier session is over; the old password no longer works.
    assert_eq!(signed_in(&site, &kept).await, StatusCode::UNAUTHORIZED);
    assert_eq!(signed_in(&site, &other).await, StatusCode::UNAUTHORIZED);
    assert_eq!(signed_in(&site, &fresh).await, StatusCode::OK);
    assert_eq!(
        sign_in(&site, PASSWORD).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(sign_in(&site, new_password).await.status(), StatusCode::OK);

    // A revoked account's session stops resolving.
    sqlx::query("UPDATE memory_facade_accounts SET revoked_at=now() WHERE id=$1")
        .bind(site.account)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(signed_in(&site, &fresh).await, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn sessions_and_agent_credentials_never_cross() {
    let site = site().await;
    let session = set_password(&site).await;
    let token = session.trim_start_matches("tm-settings=").to_owned();
    let api = site.authority.clone().router();

    // Agent and ADE service credentials do not open the settings site, as a
    // bearer or dressed up as the cookie.
    for credential in [&site.ade_token, &site.agent_token] {
        let bearer = Request::builder()
            .uri("/api/settings/v1/account")
            .header(header::HOST, HOST)
            .header(header::AUTHORIZATION, format!("Bearer {credential}"))
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            send(&site.router, bearer).await.status(),
            StatusCode::UNAUTHORIZED
        );
        for value in [
            format!("tm-settings={credential}"),
            format!(
                "tm-settings={}",
                crate::auth::hash_secret(credential.as_str())
            ),
        ] {
            assert_eq!(signed_in(&site, &value).await, StatusCode::UNAUTHORIZED);
        }
        let password = send(
            &site.router,
            post(
                "/api/settings/v1/sign-in",
                None,
                json!({"password": credential, "account": site.account}),
            ),
        )
        .await;
        assert_eq!(password.status(), StatusCode::UNAUTHORIZED);
    }

    // The session token is not an agent, host or ADE service credential.
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        format!("Bearer {token}").parse().unwrap(),
    );
    assert!(site.authority.principal(&headers, false).await.is_err());
    assert!(site.authority.principal(&headers, true).await.is_err());
    for (path, method) in [
        ("/api/memory/v1/binding", "GET"),
        ("/api/memory/v1/items", "GET"),
        ("/api/v1/memory/ade/negotiate", "POST"),
    ] {
        for cookie_too in [false, true] {
            let mut request = Request::builder()
                .method(method)
                .uri(path)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json");
            if cookie_too {
                request = request.header(header::COOKIE, &session);
            }
            let response = send(&api, request.body(Body::from("{}")).unwrap()).await;
            assert!(
                matches!(
                    response.status(),
                    StatusCode::FORBIDDEN | StatusCode::UNPROCESSABLE_ENTITY
                ),
                "{path}: {}",
                response.status()
            );
        }
    }
    // The cookie alone is nothing to the agent API.
    let cookie_only = Request::builder()
        .uri("/api/memory/v1/binding")
        .header(header::COOKIE, &session)
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        send(&api, cookie_only).await.status(),
        StatusCode::FORBIDDEN
    );

    // Each listener serves only its own routes.
    for path in [
        "/",
        "/index.html",
        "/api/settings/v1/session",
        "/api/settings/v1/account",
        "/api/settings/v1/overview",
    ] {
        let request = Request::builder()
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::COOKIE, &session)
            .body(Body::empty())
            .unwrap();
        assert_eq!(send(&api, request).await.status(), StatusCode::NOT_FOUND);
    }
    for path in ["/api/settings/v1/sign-in", "/api/settings/v1/setup"] {
        let response = send(&api, post(path, None, json!({"password": PASSWORD}))).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
    // EX-38: the memory screens' own routes exist here for the session
    // (`memory_pages_tests.rs`); the agent listener's other routes do not.
    for path in ["/health", "/api/v1/memory/ade/negotiate"] {
        let mut request = get(path, Some(&session));
        request.headers_mut().insert(
            header::AUTHORIZATION,
            format!("Bearer {}", site.agent_token).parse().unwrap(),
        );
        assert_eq!(
            send(&site.router, request).await.status(),
            StatusCode::NOT_FOUND
        );
    }
}

#[tokio::test]
async fn requests_from_another_site_or_name_are_refused() {
    let site = site().await;
    let session = set_password(&site).await;
    let sign_in_body = json!({"password": PASSWORD, "account": site.account});
    let attempt = |origin: Option<&str>, host: &str, fetch_site: Option<&str>, path: &str| {
        let mut request = Request::builder()
            .method("POST")
            .uri(path)
            .header(header::HOST, host)
            .header(header::COOKIE, &session)
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(origin) = origin {
            request = request.header(header::ORIGIN, origin);
        }
        if let Some(fetch_site) = fetch_site {
            request = request.header("sec-fetch-site", fetch_site);
        }
        request.body(Body::from(sign_in_body.to_string())).unwrap()
    };
    for path in [
        "/api/settings/v1/sign-in",
        "/api/settings/v1/sign-out",
        "/api/settings/v1/password",
        "/api/settings/v1/setup",
    ] {
        for (origin, host, fetch_site) in [
            (None, HOST, None),
            (Some("https://evil.example"), HOST, None),
            (Some("null"), HOST, None),
            (Some("http://127.0.0.1:8190"), HOST, None),
            (Some("http://localhost:8192"), HOST, None),
            (Some(ORIGIN), HOST, Some("cross-site")),
            (Some(ORIGIN), HOST, Some("same-site")),
            (Some("http://evil.example:8192"), "evil.example:8192", None),
        ] {
            let response = send(&site.router, attempt(origin, host, fetch_site, path)).await;
            assert_eq!(
                response.status(),
                StatusCode::FORBIDDEN,
                "{path} {origin:?}"
            );
            assert_eq!(body(response).await["code"], "origin_denied");
        }
    }
    // The refused sign-out did not end the session.
    assert_eq!(signed_in(&site, &session).await, StatusCode::OK);
    // A page on another name that resolves here cannot even read.
    let rebound = Request::builder()
        .uri("/api/settings/v1/session")
        .header(header::HOST, "evil.example:8192")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        send(&site.router, rebound).await.status(),
        StatusCode::FORBIDDEN
    );
    // The same request from the site itself passes, on either loopback name.
    let own = attempt(
        Some(ORIGIN),
        HOST,
        Some("same-origin"),
        "/api/settings/v1/sign-in",
    );
    assert_eq!(send(&site.router, own).await.status(), StatusCode::OK);
    let local = attempt(
        Some("http://localhost:8192"),
        "localhost:8192",
        None,
        "/api/settings/v1/sign-in",
    );
    assert_eq!(send(&site.router, local).await.status(), StatusCode::OK);
    // A form post cannot carry JSON, and other content types are refused.
    let mut form = attempt(Some(ORIGIN), HOST, None, "/api/settings/v1/sign-in");
    form.headers_mut().insert(
        header::CONTENT_TYPE,
        "application/x-www-form-urlencoded".parse().unwrap(),
    );
    assert_eq!(
        send(&site.router, form).await.status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
}

#[tokio::test]
async fn site_serves_the_built_pages_with_strict_headers() {
    let site = site().await;
    let strict = |headers: &axum::http::HeaderMap| {
        let policy = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
        assert!(policy.starts_with("default-src 'none';"));
        assert!(policy.contains("script-src 'self';"));
        assert!(policy.contains("connect-src 'self';"));
        assert!(policy.contains("frame-ancestors 'none'"));
        assert!(!policy.contains("unsafe"));
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
        assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");
        assert_eq!(headers["cross-origin-opener-policy"], "same-origin");
        assert_eq!(headers["cross-origin-resource-policy"], "same-origin");
    };
    // The page, and everything it loads, is the app built from `apps/settings`.
    let response = send(&site.router, get("/", None)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let headers = response.headers().clone();
    assert_eq!(headers[header::CONTENT_TYPE], "text/html; charset=utf-8");
    assert_eq!(headers[header::CACHE_CONTROL], "no-cache");
    strict(&headers);
    let bytes = axum::body::to_bytes(response.into_body(), 65536)
        .await
        .unwrap();
    let page = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(page.contains("<div id=\"root\"></div>"));
    // The policy forbids inline script and style; the page has none.
    assert!(!page.contains("<style") && !page.contains("style=\""));
    assert!(!page.contains("onclick") && !page.contains("<script>"));
    let loaded: Vec<String> = page
        .split('"')
        .filter_map(|part| part.strip_prefix("./assets/"))
        .map(|name| format!("/assets/{name}"))
        .collect();
    assert!(loaded.iter().any(|path| path.ends_with(".js")));
    assert!(loaded.iter().any(|path| path.ends_with(".css")));
    for path in &loaded {
        let response = send(&site.router, get(path, None)).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        // Named after their content, so a browser may keep them.
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "public, max-age=31536000, immutable"
        );
        strict(response.headers());
    }
    // The app calls the API of this listener and nothing built for tests.
    let script = loaded.iter().find(|path| path.ends_with(".js")).unwrap();
    let bytes = axum::body::to_bytes(
        send(&site.router, get(script, None)).await.into_body(),
        8 << 20,
    )
    .await
    .unwrap();
    let script = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(script.contains("api/settings/v1"));
    assert!(!script.contains("Sample data") && !script.contains("sample/fails-its-test"));

    // API answers, refusals and unknown paths are never stored.
    for (request, status) in [
        (get("/api/settings/v1/session", None), StatusCode::OK),
        (
            get("/api/settings/v1/account", None),
            StatusCode::UNAUTHORIZED,
        ),
        (
            get("/api/settings/v1/overview", None),
            StatusCode::UNAUTHORIZED,
        ),
        (get("/api/other", None), StatusCode::NOT_FOUND),
        (get("/missing.js", None), StatusCode::NOT_FOUND),
    ] {
        let path = request.uri().path().to_owned();
        let response = send(&site.router, request).await;
        assert_eq!(response.status(), status, "{path}");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        strict(response.headers());
    }
    // A file is read, never written.
    let response = send(&site.router, post("/", None, json!({}))).await;
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
}

/// A private provider profile with the release's adapters and no key.
fn provider_profile() -> (std::path::PathBuf, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let root = std::env::temp_dir().join(format!("memory-settings-site-{}", Uuid::new_v4()));
    std::fs::create_dir(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let key = root.join("fixture-key");
    std::fs::write(&key, [9u8; 32]).unwrap();
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    let model = |id| {
        json!({"provider":"claude-subscription","model":id,
        "model_revision":"claude-cli.2.1.289.contract.v1","catalog_revision":"tricktic.claude-subscription.2026-10-05.v1",
        "parameters":{},"capability":"structured_generation","placement":"cloud",
        "endpoint":"https://api.anthropic.com/v1/messages","region":"provider-global","credential":null,"space":null})
    };
    let value = json!({"contract":"tricktic.memory.subscription-worker.v1","custody_key":key,
        "claude_executable":"/unused-fixture-claude","scratch_directory":root,
        "learning":{"producer":model("claude-haiku-4-5-20251001"),"judge":model("claude-sonnet-5-5")}});
    let path = root.join("profile.json");
    std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    (root, path)
}

/// EX-36: the signed-in owner reaches the account settings API (EX-31)
/// through the session; it acts as the account's own owner grant on global
/// memory, and no other caller or request shape gets there.
#[tokio::test]
async fn signed_in_owner_reaches_the_account_settings_api_and_nobody_else() {
    let pool = crate::db::test_support::test_pool().await.unwrap();
    let mine = host_tests::account(&pool).await;
    let theirs = host_tests::account(&pool).await;
    for account in [&mine, &theirs] {
        sqlx::query("UPDATE memory_facade_grants SET capabilities=array_append(capabilities,'memory.manage_models') WHERE binding_id=$1 AND actor_kind='owner'")
            .bind(account.global).execute(&pool).await.unwrap();
    }
    let (root, profile) = provider_profile();
    let authority = Authority::with_context(
        crate::memory::runtime_authority::RuntimeAuthority::serving(pool.clone()),
    )
    .with_fixture_profile(&profile)
    .unwrap();
    let router = authority
        .settings(SettingsConfig::new(None, None).unwrap())
        .router();
    let change = |method: &str, path: &str, cookie: &str, revision: Option<&str>, body: Value| {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, ORIGIN)
            .header(header::COOKIE, cookie)
            .header(header::CONTENT_TYPE, "application/json")
            .header("idempotency-key", Uuid::new_v4().to_string());
        if let Some(revision) = revision {
            request = request.header(header::IF_MATCH, revision);
        }
        request.body(Body::from(body.to_string())).unwrap()
    };

    let issued = issue_setup_code(&pool, Some(mine.tenant), false)
        .await
        .unwrap();
    let response = send(
        &router,
        post(
            "/api/settings/v1/setup",
            None,
            json!({"code": issued.code, "password": PASSWORD}),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let session = cookie(&response);

    // Without the session there is nothing; a bearer credential is not one.
    let refused = send(&router, get("/api/settings/v1/overview", None)).await;
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(body(refused).await["code"], "sign_in_required");
    let (_, host_token) = host_tests::host_credential(&pool, mine.tenant, "current").await;
    let bearer = Request::builder()
        .uri("/api/settings/v1/overview")
        .header(header::HOST, HOST)
        .header(header::AUTHORIZATION, format!("Bearer {host_token}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        send(&router, bearer).await.status(),
        StatusCode::UNAUTHORIZED
    );

    // The owner reads the account in role terms, in the published contract.
    let response = send(&router, get("/api/settings/v1/overview", Some(&session))).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let overview = body(response).await;
    assert_eq!(overview["contract"], "tricktic.memory.settings.v1");
    assert_eq!(overview["roles"].as_array().unwrap().len(), 4);
    let accounts: Vec<&str> = overview["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|account| account["provider"].as_str().unwrap())
        .collect();
    assert_eq!(
        accounts,
        [
            "claude-subscription",
            "openrouter",
            "anthropic",
            "codex-subscription",
            "gemini",
            "grok",
            "openai"
        ]
    );
    let writer = body(
        send(
            &router,
            get("/api/settings/v1/roles/writer", Some(&session)),
        )
        .await,
    )
    .await;
    assert!(writer["choices"]
        .as_array()
        .unwrap()
        .iter()
        .any(|choice| choice["flat_rate"] == true && choice["price"].is_null()));

    // A change needs the page's own origin, the revision it read and a key.
    let path = "/api/settings/v1/accounts/openrouter";
    let key = json!({"key": "fixture-openrouter-key"});
    let mut cross_site = change("PUT", path, &session, Some("0"), key.clone());
    cross_site
        .headers_mut()
        .insert(header::ORIGIN, "https://elsewhere.example".parse().unwrap());
    let response = send(&router, cross_site).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(body(response).await["code"], "origin_denied");
    let response = send(&router, change("PUT", path, &session, None, key.clone())).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let response = send(
        &router,
        change("PUT", path, &session, Some("7"), key.clone()),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(body(response).await["code"], "revision_conflict");
    let response = send(&router, change("PUT", path, &session, Some("0"), key)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let saved = body(response).await;
    assert_eq!(saved["changed"], true);
    assert_eq!(saved["tested"], "skipped");
    assert_eq!(saved["account"]["connected"], true);
    assert!(!saved.to_string().contains("fixture-openrouter-key"));

    // It is recorded as the owner's change, on this account only.
    let history = body(send(&router, get("/api/settings/v1/history", Some(&session))).await).await;
    assert_eq!(history["items"].as_array().unwrap().len(), 1);
    assert_eq!(history["items"][0]["kind"], "account");
    assert_eq!(history["items"][0]["subject"], "openrouter");
    assert_eq!(history["items"][0]["actor"]["kind"], "owner");
    let keys: Vec<(Uuid, i64)> = sqlx::query_as(
        "SELECT tenant_id,count(*) FROM memory_provider_account_credentials WHERE tenant_id=ANY($1) AND NOT revoked GROUP BY 1",
    )
    .bind(vec![mine.tenant, theirs.tenant])
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(keys, [(mine.tenant, 1)]);

    // Unknown settings routes are refused by the API, not served as files.
    let response = send(&router, get("/api/settings/v1/secrets", Some(&session))).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let response = send(&router, get("/api/settings/v1/roles/poet", Some(&session))).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    // The device sign-in routes (EX-37) are part of the API: for an account
    // that is pasted, not signed in to, they answer that there is none.
    let login = "/api/settings/v1/accounts/openrouter/login";
    let response = send(&router, get(login, Some(&session))).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(body(response).await["code"], "not_found");
    for method in ["POST", "DELETE"] {
        let response = send(
            &router,
            change(method, login, &session, Some("1"), json!({})),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{method}");
    }

    // Both CLI policy methods traverse the real settings authority route list,
    // not only the provider router used by component tests.
    let cli = "/api/settings/v1/accounts/codex-subscription/cli";
    let response = send(&router, get(cli, Some(&session))).await;
    assert_eq!(response.status(), StatusCode::OK);
    let status = body(response).await;
    assert_eq!(status["managed"], true);
    assert_eq!(status["policy"]["mode"], "follow_latest");
    let response = send(
        &router,
        change(
            "PUT",
            cli,
            &session,
            Some("0"),
            json!({"mode":"stay","version":"0.160.0"}),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await["revision"], 1);
    let status = body(send(&router, get(cli, Some(&session))).await).await;
    assert_eq!(status["policy"]["version"], "0.160.0");
    let history = body(send(&router, get("/api/settings/v1/history", Some(&session))).await).await;
    assert_eq!(history["items"][0]["action"], "cli_policy_changed");

    // The session is only as good as the account's own owner grant: without
    // one for model settings, the API says the account is not ready.
    sqlx::query("UPDATE memory_facade_grants SET capabilities=array_remove(capabilities,'memory.manage_models') WHERE binding_id=$1 AND actor_kind='owner'")
        .bind(mine.global).execute(&pool).await.unwrap();
    let response = send(&router, get("/api/settings/v1/overview", Some(&session))).await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(body(response).await["code"], "account_not_ready");
    // Sign-in itself still works.
    assert_eq!(
        send(&router, get("/api/settings/v1/account", Some(&session)))
            .await
            .status(),
        StatusCode::OK
    );
    let _ = std::fs::remove_dir_all(root);
}

/// A service started without a provider profile still serves the site and
/// sign-in; the settings API says model settings are not loaded.
#[tokio::test]
async fn settings_api_is_unavailable_without_a_provider_profile() {
    let site = site().await;
    let session = set_password(&site).await;
    let response = send(
        &site.router,
        get("/api/settings/v1/overview", Some(&session)),
    )
    .await;
    assert!(matches!(
        response.status(),
        StatusCode::CONFLICT | StatusCode::SERVICE_UNAVAILABLE
    ));
    assert_eq!(
        signed_in(&site, &session).await,
        StatusCode::OK,
        "sign-in is separate from the settings API"
    );
}

#[tokio::test]
async fn https_address_gets_a_secure_host_cookie() {
    let (authority, scope, ..) = tests::fixture().await;
    let config = SettingsConfig::new(
        None,
        Some("https://memory.example.ts.net, http://localhost:8192"),
    )
    .unwrap();
    let router = authority.settings(config).router();
    let issued = issue_setup_code(&authority.pool, Some(scope.tenant_id), false)
        .await
        .unwrap();
    let request = Request::builder()
        .method("POST")
        .uri("/api/settings/v1/setup")
        .header(header::HOST, "memory.example.ts.net")
        .header(header::ORIGIN, "https://memory.example.ts.net")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"code": issued.code, "password": PASSWORD}).to_string(),
        ))
        .unwrap();
    let response = send(&router, request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let set_cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(set_cookie.starts_with("__Host-tm-settings="));
    assert!(set_cookie.split("; ").any(|part| part == "Secure"));
    let view = Request::builder()
        .uri("/api/settings/v1/account")
        .header(header::HOST, "memory.example.ts.net")
        .header(header::COOKIE, cookie(&response))
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&router, view).await.status(), StatusCode::OK);
    // The default address is not admitted once origins are listed.
    assert_eq!(
        send(&router, get("/", None)).await.status(),
        StatusCode::FORBIDDEN
    );
}

#[test]
fn settings_address_is_loopback_unless_an_https_origin_is_named() {
    assert_eq!(DEFAULT_LISTEN, "127.0.0.1:8192");
    let default = SettingsConfig::new(None, None).unwrap();
    assert!(default.listen.ip().is_loopback());
    assert_eq!(default.listen.port(), 8192);
    assert!(SettingsConfig::new(Some("[::1]:8192"), None).is_ok());
    // Off loopback without a named HTTPS origin, or with plain HTTP: refused.
    assert!(SettingsConfig::new(Some("0.0.0.0:8192"), None).is_err());
    assert!(SettingsConfig::new(Some("100.64.0.1:8192"), None).is_err());
    assert!(SettingsConfig::new(
        Some("0.0.0.0:8192"),
        Some("https://memory.example.ts.net,http://localhost:8192")
    )
    .is_err());
    assert!(
        SettingsConfig::new(Some("0.0.0.0:8192"), Some("https://memory.example.ts.net")).is_ok()
    );
    for origin in [
        "http://memory.example.ts.net",
        "http://192.168.1.10:8192",
        "ftp://localhost",
        "https://memory.example.ts.net/path",
        "https://user@memory.example.ts.net",
        "memory.example.ts.net",
    ] {
        assert!(SettingsConfig::new(None, Some(origin)).is_err(), "{origin}");
    }
    assert!(SettingsConfig::new(Some("not an address"), None).is_err());
}
