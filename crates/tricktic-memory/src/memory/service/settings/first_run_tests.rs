use super::{first_run, tls, SettingsConfig};
use crate::db::scratch::ScratchDatabase;
use crate::memory::{
    runtime_authority::RuntimeAuthority,
    service::{
        settings_tests::{body, cookie, get, post, send, HOST, ORIGIN, PASSWORD},
        Authority,
    },
};
use axum::{
    body::Body,
    http::{header, Request, StatusCode},
    Router,
};
use serde_json::{json, Value};
use std::{net::IpAddr, os::unix::fs::PermissionsExt, path::PathBuf};

const AGENT_URL: &str = "http://127.0.0.1:8190";
const STATE: &str = "/api/settings/v1/first-run";

/// A new install: an empty database, then `memory-service first-run`.
struct Install {
    pool: sqlx::PgPool,
    authority: Authority,
    site: Router,
    agents: Router,
    folder: PathBuf,
    code: String,
    _scratch: ScratchDatabase,
}

impl Drop for Install {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn config(folder: &std::path::Path) -> SettingsConfig {
    SettingsConfig::new(None, None)
        .unwrap()
        .with_certificate_home(IpAddr::from([127, 0, 0, 1]), folder.join("tls"))
}

async fn install() -> Install {
    let scratch = ScratchDatabase::create("firstrun").await;
    let pool = crate::db::connect_url(scratch.url()).await.unwrap();
    assert_eq!(
        crate::db::schema_updates(&pool).await.unwrap().unwrap().0,
        0
    );
    let done = first_run(&pool, AGENT_URL).await.unwrap();
    assert!(done.created);
    let authority = Authority::with_context(RuntimeAuthority::serving(pool.clone()));
    let folder =
        std::env::temp_dir().join(format!("tm-first-run-{}", memory_protocol::Uuid::new_v4()));
    let settings = authority.settings(config(&folder));
    let site = settings.clone().router();
    let agents = authority.clone().router();
    settings.open_address(site.clone(), agents.clone()).await;
    Install {
        pool,
        authority,
        site,
        agents,
        folder,
        code: done.setup.unwrap().code,
        _scratch: scratch,
    }
}

/// The first password, through the site's own setup route.
async fn owner(install: &Install) -> String {
    owner_with(install, &install.code).await
}

async fn owner_with(install: &Install, code: &str) -> String {
    let response = send(
        &install.site,
        post(
            "/api/settings/v1/setup",
            None,
            json!({"code": code, "password": PASSWORD}),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    cookie(&response)
}

async fn report(install: &Install, token: Option<&str>, body: Value) -> StatusCode {
    send(
        &install.agents,
        agent_post("/api/memory/v1/host/install-report", token, body),
    )
    .await
    .status()
}

fn put(path: &str, cookie: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method("PUT")
        .uri(path)
        .header(header::HOST, HOST)
        .header(header::ORIGIN, ORIGIN)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, cookie)
        .body(Body::from(body.to_string()))
        .unwrap()
}

async fn state(install: &Install, cookie: &str) -> Value {
    let response = send(&install.site, get(STATE, Some(cookie))).await;
    assert_eq!(response.status(), StatusCode::OK);
    body(response).await
}

fn agent_post(path: &str, token: Option<&str>, body: Value) -> Request<Body> {
    let mut request = Request::builder()
        .method("POST")
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    request.body(Body::from(body.to_string())).unwrap()
}

/// The one-time code inside a copyable install step.
fn code_in(command: &str) -> String {
    command.rsplit(' ').next().unwrap().to_owned()
}

async fn new_install_step(install: &Install, cookie: &str) -> Value {
    let response = send(
        &install.site,
        post(&format!("{STATE}/agent"), Some(cookie), json!({})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    body(response).await
}

#[tokio::test]
async fn first_run_prepares_an_empty_database_and_is_safe_to_repeat() {
    let install = install().await;
    let pool = &install.pool;
    let (applied, total) = crate::db::schema_updates(pool).await.unwrap().unwrap();
    assert!(total > 0 && applied == total);

    // Before sign-in the page learns only that the install is ready for a password.
    let check = body(send(&install.site, get(&format!("{STATE}/check"), None)).await).await;
    assert_eq!(
        check,
        json!({"database": "ready", "account": true, "guide": true})
    );
    let session = body(send(&install.site, get("/api/settings/v1/session", None)).await).await;
    assert_eq!(session["setup_required"], true);
    assert_eq!(
        send(&install.site, get(STATE, None)).await.status(),
        StatusCode::UNAUTHORIZED
    );

    // One account, with global memory open for use and an owner grant that
    // may manage models, as the settings pages need.
    let (accounts, mode, paused, ready): (i64, String, bool, bool) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM memory_facade_accounts),s.mode,s.paused,s.restore_ready \
         FROM memory_facade_bindings b JOIN memory_item_store_state s ON s.binding_id=b.id \
         WHERE b.scope_type='global_user'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        (accounts, mode.as_str(), paused, ready),
        (1, "learn", false, true)
    );
    let manages: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM memory_facade_grants WHERE actor_kind='owner' AND NOT read_only \
         AND 'memory.manage_models'=ANY(capabilities) AND expires_at>clock_timestamp()+interval '50 years')",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(manages);

    // Again before the password is set: nothing new is created, and only the
    // newest code works.
    let again = first_run(pool, AGENT_URL).await.unwrap();
    assert!(!again.created);
    assert_eq!(
        again.account_id,
        sqlx::query_scalar::<_, memory_protocol::Uuid>("SELECT id FROM memory_facade_accounts")
            .fetch_one(pool)
            .await
            .unwrap()
    );
    let stale = send(
        &install.site,
        post(
            "/api/settings/v1/setup",
            None,
            json!({"code": install.code, "password": PASSWORD}),
        ),
    )
    .await;
    assert_eq!(stale.status(), StatusCode::FORBIDDEN);
    let cookie = owner_with(&install, &again.setup.unwrap().code).await;

    // With a password set there is no code to give, and the guide is open.
    let third = first_run(pool, AGENT_URL).await.unwrap();
    assert!(!third.created && third.setup.is_none());
    let guide = state(&install, &cookie).await;
    assert_eq!(guide["finished"], false);
    assert_eq!(
        guide["database"],
        json!({"state": "ready", "applied": total, "total": total})
    );
    assert_eq!(guide["address"]["state"], "todo");
    assert_eq!(guide["agent"]["state"], "todo");

    // The database step's own action is harmless when nothing is pending.
    let updated = send(
        &install.site,
        post(&format!("{STATE}/database"), Some(&cookie), json!(null)),
    )
    .await;
    assert_eq!(updated.status(), StatusCode::OK);

    // Leaving the guide is remembered for the account.
    let finished = send(
        &install.site,
        post(&format!("{STATE}/finish"), Some(&cookie), json!(null)),
    )
    .await;
    assert_eq!(body(finished).await["finished"], true);
    assert_eq!(state(&install, &cookie).await["finished"], true);
}

#[tokio::test]
async fn an_install_that_already_had_accounts_is_never_given_another() {
    let (pool, _scratch) = ScratchDatabase::migrated("firstrun").await;
    for name in ["one", "two"] {
        let user: memory_protocol::Uuid =
            sqlx::query_scalar("INSERT INTO users(display_name) VALUES($1) RETURNING id")
                .bind(name)
                .fetch_one(&pool)
                .await
                .unwrap();
        let authority = memory_protocol::Uuid::new_v4();
        sqlx::query("INSERT INTO memory_facade_authorities(id,installation_id,base_url,epoch) VALUES($1,$2,$3,1)")
            .bind(authority)
            .bind(memory_protocol::Uuid::new_v4())
            .bind(format!("http://127.0.0.1:1/{name}"))
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES($1,$2,$3,$4)")
            .bind(memory_protocol::Uuid::new_v4())
            .bind(user)
            .bind(authority)
            .bind(name)
            .execute(&pool)
            .await
            .unwrap();
        let outcome = first_run(&pool, AGENT_URL).await;
        if name == "one" {
            // The one existing account gets a code; no second account appears.
            let done = outcome.unwrap();
            assert!(!done.created && done.setup.is_some());
        } else {
            assert!(outcome.is_err());
        }
    }
    let accounts: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_facade_accounts")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(accounts, 2);
}

#[tokio::test]
async fn the_first_agent_is_connected_with_a_one_time_code_and_verified_by_its_report() {
    let install = install().await;
    let cookie = owner(&install).await;

    // The installer is served to anyone; it holds no secret.
    let script = send(&install.agents, get("/api/memory/v1/host/install.py", None)).await;
    assert_eq!(script.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(script.into_body(), 1 << 20)
        .await
        .unwrap();
    assert!(std::str::from_utf8(&bytes).unwrap().contains("--code"));

    let first = new_install_step(&install, &cookie).await;
    let command = first["install"]["command"].as_str().unwrap();
    assert!(command.starts_with(&format!(
        "curl -fsS {AGENT_URL}/api/memory/v1/host/install.py | python3 - --url {AGENT_URL} --code "
    )));
    assert_eq!(first["agent"]["state"], "waiting");
    let stored: String = sqlx::query_scalar("SELECT code_hash FROM memory_host_install_codes")
        .fetch_one(&install.pool)
        .await
        .unwrap();
    assert!(!stored.contains(&code_in(command)));

    // A new step ends the earlier unused code.
    let second = new_install_step(&install, &cookie).await;
    let code = code_in(second["install"]["command"].as_str().unwrap());
    let exchange = |code: String| {
        send(
            &install.agents,
            agent_post(
                "/api/memory/v1/host/install-code",
                None,
                json!({"code": code}),
            ),
        )
    };
    assert_eq!(
        exchange(code_in(command)).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        exchange("AAAAA-AAAAA-AAAAA-AAAAA-AAAAA".into())
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let issued = exchange(code.to_lowercase()).await;
    assert_eq!(issued.status(), StatusCode::OK);
    let credential = body(issued).await;
    let token = credential["token"].as_str().unwrap().to_owned();
    assert!(token.starts_with("memhost_"));
    // Once only.
    assert_eq!(exchange(code).await.status(), StatusCode::FORBIDDEN);
    assert_eq!(state(&install, &cookie).await["agent"]["state"], "waiting");

    // The credential is a real host credential: it fetches the client bundle.
    let manifest = Request::builder()
        .uri("/api/memory/v1/host/client-bundle")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header("x-memory-scope", "global_user")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        send(&install.agents, manifest).await.status(),
        StatusCode::OK
    );

    // A report needs that credential, and only known names and states are kept.
    let healthy = json!({"overall_state": "healthy", "components": {
        "claude": "healthy", "codex": "healthy", "muse": "unsupported", "made-up": "healthy", "agy": "<script>"}});
    assert_eq!(
        report(&install, None, healthy.clone()).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        report(&install, Some("memhost_wrong"), healthy.clone()).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        report(
            &install,
            Some(&token),
            json!({"overall_state": "wonderful", "components": {}})
        )
        .await,
        StatusCode::BAD_REQUEST
    );
    // The answer says whether the computer may act: a guide code needs no approval.
    assert_eq!(
        report(&install, Some(&token), healthy).await,
        StatusCode::OK
    );
    let connected = state(&install, &cookie).await;
    assert_eq!(connected["agent"]["state"], "connected");
    assert_eq!(connected["agent"]["agents"], json!(["claude", "codex"]));

    // Starting another install step does not undo a computer that works.
    let third = new_install_step(&install, &cookie).await;
    assert_eq!(third["agent"]["state"], "connected");
}

#[tokio::test]
async fn an_install_that_reports_a_problem_is_shown_as_failed() {
    let install = install().await;
    let cookie = owner(&install).await;
    let step = new_install_step(&install, &cookie).await;
    let code = code_in(step["install"]["command"].as_str().unwrap());
    let issued = send(
        &install.agents,
        agent_post(
            "/api/memory/v1/host/install-code",
            None,
            json!({"code": code}),
        ),
    )
    .await;
    let token = body(issued).await["token"].as_str().unwrap().to_owned();
    let reported = send(
        &install.agents,
        agent_post(
            "/api/memory/v1/host/install-report",
            Some(&token),
            json!({"overall_state": "misconfigured", "components": {"claude": "failed", "codex": "healthy"}}),
        ),
    )
    .await;
    assert_eq!(reported.status(), StatusCode::OK);
    assert_eq!(body(reported).await["approved"], true);
    let guide = state(&install, &cookie).await;
    assert_eq!(guide["agent"]["state"], "failed");
    assert_eq!(guide["agent"]["failed"], json!(["claude"]));

    // An agent on another computer needs an HTTPS address first.
    let remote = send(
        &install.site,
        post(
            &format!("{STATE}/agent"),
            Some(&cookie),
            json!({"remote": true}),
        ),
    )
    .await;
    assert_eq!(remote.status(), StatusCode::CONFLICT);
    assert_eq!(body(remote).await["code"], "no_agent_address");
}

#[tokio::test]
async fn the_agents_own_memory_states_are_kept_filtered_and_replaced_by_each_report() {
    let install = install().await;
    let cookie = owner(&install).await;
    let step = new_install_step(&install, &cookie).await;
    let code = code_in(step["install"]["command"].as_str().unwrap());
    let issued = send(
        &install.agents,
        agent_post(
            "/api/memory/v1/host/install-code",
            None,
            json!({"code": code}),
        ),
    )
    .await;
    let token = body(issued).await["token"].as_str().unwrap().to_owned();
    let stored = || async {
        sqlx::query_as::<_, (Value, Value)>(
            "SELECT c.agents,i.report FROM memory_host_credentials c \
             JOIN memory_host_install_codes i ON i.host_credential_id=c.id",
        )
        .fetch_one(&install.pool)
        .await
        .unwrap()
    };

    // Only the agents and states this service knows are kept.
    let reported = json!({"overall_state": "healthy",
        "components": {"claude": "healthy", "codex": "healthy"},
        "builtin_memory": {"claude": "off", "codex": "unknown_version",
            "muse": "off", "agy": "<script>", "gemini": "on"}});
    assert_eq!(
        report(&install, Some(&token), reported).await,
        StatusCode::OK
    );
    let (agents, summary) = stored().await;
    let kept = json!({"claude": "off", "codex": "unknown_version"});
    assert_eq!(agents["builtin_memory"], kept);
    assert_eq!(summary["builtin_memory"], kept);
    // The guide still lists only the agents that were set up.
    let guide = state(&install, &cookie).await;
    assert_eq!(guide["agent"]["state"], "connected");
    assert_eq!(guide["agent"]["agents"], json!(["claude", "codex"]));

    // A value it does not know is dropped, not stored as text.
    let odd = json!({"overall_state": "healthy", "components": {"claude": "healthy"},
        "builtin_memory": {"claude": "maybe", "codex": 1}});
    assert_eq!(report(&install, Some(&token), odd).await, StatusCode::OK);
    let (agents, summary) = stored().await;
    assert!(agents.get("builtin_memory").is_none());
    assert!(summary.get("builtin_memory").is_none());

    // An installer from before EX-79 sends none: the report still counts and
    // no earlier answer is left standing.
    let on = json!({"overall_state": "healthy", "components": {"claude": "healthy"},
        "builtin_memory": {"claude": "on"}});
    assert_eq!(report(&install, Some(&token), on).await, StatusCode::OK);
    assert_eq!(stored().await.0["builtin_memory"], json!({"claude": "on"}));
    let older = json!({"overall_state": "healthy", "components": {"claude": "healthy"}});
    assert_eq!(report(&install, Some(&token), older).await, StatusCode::OK);
    let (agents, _) = stored().await;
    assert_eq!(agents, json!({"claude": "healthy"}));
}

#[tokio::test]
async fn an_added_address_is_admitted_and_marked_working_when_used() {
    let install = install().await;
    let cookie = owner(&install).await;
    let address = format!("{STATE}/address");
    let through = |host: &'static str| {
        Request::builder()
            .uri(STATE)
            .header(header::HOST, host)
            .header(header::COOKIE, cookie.clone())
            .body(Body::empty())
            .unwrap()
    };

    // A name nobody added is refused, as before.
    assert_eq!(
        send(&install.site, through("memory.example.test"))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let local = send(
        &install.site,
        put(&address, &cookie, json!({"mode": "local"})),
    )
    .await;
    assert_eq!(body(local).await["address"]["state"], "done");

    // Plain HTTP stays on this computer.
    for refused in [
        "http://memory.example.test",
        "memory.example.test",
        "https://memory.example.test/path",
    ] {
        let response = send(
            &install.site,
            put(
                &address,
                &cookie,
                json!({"mode": "address", "site_origin": refused}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{refused}");
        assert_eq!(body(response).await["code"], "address_not_https");
    }
    let added = send(
        &install.site,
        put(
            &address,
            &cookie,
            json!({"mode": "address", "site_origin": "https://Memory.Example.test", "agent_origin": "https://agents.example.test:8190"}),
        ),
    )
    .await;
    assert_eq!(added.status(), StatusCode::OK);
    let added = body(added).await;
    assert_eq!(added["address"]["state"], "waiting");
    assert_eq!(
        added["address"]["site_origin"],
        "https://memory.example.test"
    );
    assert_eq!(added["address"]["here"], false);
    assert_eq!(added["agent"]["remote"], true);

    // The step turns done when the signed-in owner uses the site through it.
    let seen = send(&install.site, through("memory.example.test")).await;
    assert_eq!(seen.status(), StatusCode::OK);
    let seen = body(seen).await;
    assert_eq!(seen["address"]["state"], "done");
    assert_eq!(seen["address"]["here"], true);
    assert_eq!(state(&install, &cookie).await["address"]["state"], "done");

    // An agent on another computer gets the HTTPS address in its step.
    let remote = send(
        &install.site,
        post(
            &format!("{STATE}/agent"),
            Some(&cookie),
            json!({"remote": true}),
        ),
    )
    .await;
    let remote = body(remote).await;
    assert!(remote["install"]["command"]
        .as_str()
        .unwrap()
        .contains("--url https://agents.example.test:8190 --code "));

    // The choice survives a restart; going back to this computer only ends it.
    let restarted = install.authority.settings(config(&install.folder));
    let site = restarted.clone().router();
    restarted
        .open_address(site.clone(), install.agents.clone())
        .await;
    assert_eq!(
        send(&site, through("memory.example.test")).await.status(),
        StatusCode::OK
    );
    let local = send(&site, put(&address, &cookie, json!({"mode": "local"}))).await;
    assert_eq!(local.status(), StatusCode::OK);
    assert_eq!(
        send(&site, through("memory.example.test")).await.status(),
        StatusCode::FORBIDDEN
    );
}

/// Where a reply's fields differ from the published example of it
/// (docs/specs/fixtures/memory-settings): a field one has and the other
/// lacks. A null on either side matches anything.
fn shape_differences(published: &Value, reply: &Value, path: &str) -> Vec<String> {
    match (published, reply) {
        (Value::Object(left), Value::Object(right)) => left
            .keys()
            .chain(right.keys())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .flat_map(|key| match (left.get(key), right.get(key)) {
                (Some(a), Some(b)) => shape_differences(a, b, &format!("{path}.{key}")),
                (Some(_), None) => vec![format!("{path}.{key}: missing from the reply")],
                _ => vec![format!("{path}.{key}: not in the published example")],
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn published(name: &str) -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/specs/fixtures/memory-settings")
        .join(name);
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[tokio::test]
async fn a_server_without_a_screen_can_be_given_its_address_before_the_first_visit() {
    let install = install().await;
    // Plain HTTP off this computer is refused here as everywhere.
    for refused in [
        "http://memory.example.test",
        "memory.example.test",
        "https://memory.example.test/x",
    ] {
        assert!(
            super::preset_address(&install.pool, refused, None)
                .await
                .is_err(),
            "{refused}"
        );
    }
    assert!(super::preset_address(
        &install.pool,
        "https://memory.example.test",
        Some("http://agents.example.test")
    )
    .await
    .is_err());
    let saved = super::preset_address(
        &install.pool,
        "https://Memory.Example.test/",
        Some("https://agents.example.test"),
    )
    .await
    .unwrap();
    assert_eq!(saved, "https://memory.example.test");

    // The service that starts next answers at that address: the first visit,
    // setup code and all, can go through it.
    let started = install.authority.settings(config(&install.folder));
    let site = started.clone().router();
    started
        .open_address(site.clone(), install.agents.clone())
        .await;
    let setup = Request::builder()
        .method("POST")
        .uri("/api/settings/v1/setup")
        .header(header::HOST, "memory.example.test")
        .header(header::ORIGIN, "https://memory.example.test")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"code": install.code, "password": PASSWORD}).to_string(),
        ))
        .unwrap();
    let response = send(&site, setup).await;
    assert_eq!(response.status(), StatusCode::OK);
    let secure = cookie(&response);
    assert!(secure.starts_with("__Host-tm-settings="));
    let guide = Request::builder()
        .uri(STATE)
        .header(header::HOST, "memory.example.test")
        .header(header::COOKIE, secure)
        .body(Body::empty())
        .unwrap();
    let guide = body(send(&site, guide).await).await;
    // Signing in through it is what marks it working.
    assert_eq!(guide["address"]["state"], "done");
    assert_eq!(guide["address"]["mode"], "address");
    assert_eq!(guide["agent"]["remote"], true);
}

fn free_ports() -> (u16, u16) {
    let port = || {
        std::net::TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    };
    let (site, agents) = (port(), port());
    if site == agents {
        free_ports()
    } else {
        (site, agents)
    }
}

/// A browser that trusts exactly this certificate and finds the name here.
fn browser(certificate: &str, ports: [u16; 2]) -> reqwest::Client {
    let mut builder = reqwest::Client::builder()
        .tls_built_in_root_certs(false)
        .add_root_certificate(reqwest::Certificate::from_pem(certificate.as_bytes()).unwrap());
    for port in ports {
        builder = builder.resolve("memory.test", ([127, 0, 0, 1], port).into());
    }
    builder.build().unwrap()
}

#[tokio::test]
async fn an_installed_certificate_is_checked_kept_private_and_served() {
    let install = install().await;
    let cookie = owner(&install).await;
    let address = format!("{STATE}/address");
    let (site_port, agent_port) = free_ports();
    let (certificate, key) = tls::tests::certificate("memory.test", 90);
    let change = |host: &str, certificate: &str, key: &str, site_port: u16, agent_port: u16| {
        put(
            &address,
            &cookie,
            json!({"mode": "certificate", "host": host, "site_port": site_port, "agent_port": agent_port,
                   "certificate": certificate, "private_key": key}),
        )
    };

    // Each thing that can be wrong is refused with its own reason, and nothing is kept.
    let (expired, expired_key) = tls::tests::certificate("memory.test", -1);
    let (_, other_key) = tls::tests::certificate("memory.test", 90);
    for (request, status, code) in [
        (
            change(
                "memory.test",
                "not a certificate",
                &key,
                site_port,
                agent_port,
            ),
            StatusCode::BAD_REQUEST,
            "certificate_not_readable",
        ),
        (
            change(
                "memory.test",
                &certificate,
                "not a key",
                site_port,
                agent_port,
            ),
            StatusCode::BAD_REQUEST,
            "certificate_key_not_readable",
        ),
        (
            change(
                "memory.test",
                &certificate,
                &other_key,
                site_port,
                agent_port,
            ),
            StatusCode::BAD_REQUEST,
            "certificate_key_mismatch",
        ),
        (
            change("memory.test", &expired, &expired_key, site_port, agent_port),
            StatusCode::BAD_REQUEST,
            "certificate_expired",
        ),
        (
            change("other.test", &certificate, &key, site_port, agent_port),
            StatusCode::BAD_REQUEST,
            "certificate_name_mismatch",
        ),
        (
            change(
                "https://memory.test",
                &certificate,
                &key,
                site_port,
                agent_port,
            ),
            StatusCode::BAD_REQUEST,
            "address_not_a_name",
        ),
        (
            change("memory.test", &certificate, &key, site_port, site_port),
            StatusCode::BAD_REQUEST,
            "ports_not_usable",
        ),
    ] {
        let response = send(&install.site, request).await;
        assert_eq!(response.status(), status, "{code}");
        assert_eq!(body(response).await["code"], code);
    }
    assert!(tls::load(&install.folder.join("tls")).is_none());
    assert_eq!(state(&install, &cookie).await["address"]["state"], "todo");

    // A port something else holds: refused, and still nothing is kept.
    // The OS may hand back the released site port; that is a different refusal.
    let held = std::iter::repeat_with(|| std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap())
        .find(|held| held.local_addr().unwrap().port() != site_port)
        .unwrap();
    let busy = send(
        &install.site,
        change(
            "memory.test",
            &certificate,
            &key,
            site_port,
            held.local_addr().unwrap().port(),
        ),
    )
    .await;
    assert_eq!(busy.status(), StatusCode::CONFLICT);
    assert_eq!(body(busy).await["code"], "port_unavailable");
    assert!(tls::load(&install.folder.join("tls")).is_none());
    let client = browser(&certificate, [site_port, agent_port]);
    let check = format!("https://memory.test:{site_port}{STATE}/check");
    assert!(client.get(&check).send().await.is_err());

    // Installed: both the site and the agent API answer over HTTPS at once.
    let installed = send(
        &install.site,
        change("Memory.test", &certificate, &key, site_port, agent_port),
    )
    .await;
    assert_eq!(installed.status(), StatusCode::OK);
    let installed = body(installed).await;
    assert_eq!(installed["address"]["state"], "waiting");
    assert_eq!(
        installed["address"]["site_origin"],
        format!("https://memory.test:{site_port}")
    );
    assert_eq!(
        installed["address"]["agent_origin"],
        format!("https://memory.test:{agent_port}")
    );
    let days = installed["address"]["certificate"]["days_left"]
        .as_i64()
        .unwrap();
    assert!((89..=90).contains(&days));
    assert_eq!(installed["address"]["certificate"]["expires_soon"], false);
    // The page's test backend is held to these same examples.
    assert_eq!(
        shape_differences(&published("first-run.json"), &installed, "$"),
        Vec::<String>::new()
    );
    let step = new_install_step(&install, &cookie).await;
    assert_eq!(
        shape_differences(&published("first-run-install.json"), &step, "$"),
        Vec::<String>::new()
    );
    let before_sign_in =
        body(send(&install.site, get(&format!("{STATE}/check"), None)).await).await;
    assert_eq!(
        shape_differences(&published("first-run-check.json"), &before_sign_in, "$"),
        Vec::<String>::new()
    );
    let folder = install.folder.join("tls");
    let mode = |name: &str| {
        std::fs::metadata(folder.join(name))
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    };
    assert_eq!((mode("key.pem"), mode("certificate.pem")), (0o600, 0o600));
    assert!(!installed.to_string().contains("PRIVATE KEY"));

    let answer = client.get(&check).send().await.unwrap();
    assert_eq!(answer.status(), 200);
    assert_eq!(answer.json::<Value>().await.unwrap()["database"], "ready");
    let health = client
        .get(format!("https://memory.test:{agent_port}/health"))
        .send()
        .await
        .unwrap();
    assert_eq!(health.status(), 204);

    // Signing in through the new address finishes the step, with a cookie
    // only HTTPS carries.
    let signed = client
        .post(format!(
            "https://memory.test:{site_port}/api/settings/v1/sign-in"
        ))
        .header("origin", format!("https://memory.test:{site_port}"))
        .json(&json!({"password": PASSWORD}))
        .send()
        .await
        .unwrap();
    assert_eq!(signed.status(), 200);
    let secure = signed.headers()["set-cookie"].to_str().unwrap().to_owned();
    assert!(secure.starts_with("__Host-tm-settings=") && secure.contains("; Secure"));
    let through = client
        .get(format!("https://memory.test:{site_port}{STATE}"))
        .header("cookie", secure.split(';').next().unwrap())
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(through["address"]["state"], "done");
    assert_eq!(through["address"]["here"], true);

    // Replacing the certificate needs no restart and keeps the step done.
    // Every new connection gets the new one: a browser that trusts only the
    // old certificate is refused, while a connection that was already open
    // simply runs on until it closes.
    let (renewed, renewed_key) = tls::tests::certificate("memory.test", 10);
    let replaced = send(
        &install.site,
        change("memory.test", &renewed, &renewed_key, site_port, agent_port),
    )
    .await;
    let replaced = body(replaced).await;
    assert_eq!(replaced["address"]["state"], "done");
    assert_eq!(replaced["address"]["certificate"]["expires_soon"], true);
    let old_only = browser(&certificate, [site_port, agent_port]);
    assert!(old_only.get(&check).send().await.is_err());
    let renewed_client = browser(&renewed, [site_port, agent_port]);
    assert_eq!(
        renewed_client.get(&check).send().await.unwrap().status(),
        200
    );

    // Back to this computer only: the listeners stop, open connections end
    // with them, and the pair is removed.
    let again = send(
        &install.site,
        put(&address, &cookie, json!({"mode": "local"})),
    )
    .await;
    assert_eq!(again.status(), StatusCode::OK);
    assert!(renewed_client.get(&check).send().await.is_err());
    assert!(tls::load(&folder).is_none());
    // Installed again, then swapped for an address in front of Memory: the
    // listeners stop there too.
    let back = send(
        &install.site,
        change("memory.test", &renewed, &renewed_key, site_port, agent_port),
    )
    .await;
    assert_eq!(back.status(), StatusCode::OK);
    let stopped = send(
        &install.site,
        put(
            &address,
            &cookie,
            json!({"mode": "address", "site_origin": format!("https://memory.test:{site_port}")}),
        ),
    )
    .await;
    assert_eq!(stopped.status(), StatusCode::OK);
    assert!(renewed_client.get(&check).send().await.is_err());
}

#[tokio::test]
async fn a_saved_certificate_is_served_again_after_a_restart() {
    let install = install().await;
    let cookie = owner(&install).await;
    let (site_port, agent_port) = free_ports();
    let (certificate, key) = tls::tests::certificate("memory.test", 5);
    // What an earlier process left: the pair in its folder and the choice.
    tls::save(&install.folder.join("tls"), &certificate, &key).unwrap();
    sqlx::query("INSERT INTO memory_site_address(mode,site_origin,agent_origin,site_port,agent_port,verified_at) VALUES('certificate',$1,$2,$3,$4,clock_timestamp())")
        .bind(format!("https://memory.test:{site_port}"))
        .bind(format!("https://memory.test:{agent_port}"))
        .bind(i32::from(site_port))
        .bind(i32::from(agent_port))
        .execute(&install.pool)
        .await
        .unwrap();
    let client = browser(&certificate, [site_port, agent_port]);
    let check = format!("https://memory.test:{site_port}{STATE}/check");
    assert!(client.get(&check).send().await.is_err());

    let started = install.authority.settings(config(&install.folder));
    let site = started.clone().router();
    started
        .open_address(site.clone(), install.agents.clone())
        .await;
    assert_eq!(client.get(&check).send().await.unwrap().status(), 200);
    let guide = body(send(&site, get(STATE, Some(&cookie))).await).await;
    assert_eq!(guide["address"]["state"], "done");
    assert_eq!(guide["address"]["certificate"]["expires_soon"], true);

    // A second process cannot take the same ports. Its guide says so, and its
    // site still answers on this computer.
    let second = install.authority.settings(config(&install.folder));
    let other = second.clone().router();
    second
        .open_address(other.clone(), install.agents.clone())
        .await;
    let seen = body(send(&other, get(STATE, Some(&cookie))).await).await;
    assert_eq!(seen["address"]["state"], "failed");
    assert_eq!(seen["address"]["problem"], "port_unavailable");

    // A certificate that ran out while Memory was stopped is not served.
    let (old, old_key) = tls::tests::certificate("memory.test", -1);
    tls::save(&install.folder.join("tls"), &old, &old_key).unwrap();
    let third = install.authority.settings(config(&install.folder));
    let late = third.clone().router();
    third
        .open_address(late.clone(), install.agents.clone())
        .await;
    let seen = body(send(&late, get(STATE, Some(&cookie))).await).await;
    assert_eq!(seen["address"]["problem"], "certificate_expired");
}
