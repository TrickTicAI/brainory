//! Explicit fixture, closed preparation or serving service; never implicit
//! live activation. Serving admits only bindings an operator enabled.
use tricktic_memory::{
    db,
    memory::{
        preparation_profile, reference, runtime_authority::RuntimeAuthority, service::serving,
        service::settings, service::Authority,
    },
};

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> anyhow::Result<()> {
    let mode = std::env::var("TRICKTIC_MEMORY_MODE").unwrap_or_default();
    if !matches!(
        mode.as_str(),
        "owned-fixture" | "closed-preparation" | "serving"
    ) {
        anyhow::bail!("explicit owned-fixture, closed-preparation or serving mode required");
    }
    let url = std::env::var("TRICKTIC_MEMORY_DATABASE_URL")
        .map_err(|_| anyhow::anyhow!("dedicated memory database configuration missing"))?;
    let pool = db::connect_url(&url).await?;
    let args: Vec<String> = std::env::args().skip(1).collect();
    let address: std::net::SocketAddr = std::env::var("TRICKTIC_MEMORY_LISTEN")
        .unwrap_or_else(|_| "127.0.0.1:8190".into())
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid service listen configuration"))?;
    match args.first().map(String::as_str) {
        Some("migrate") => {
            if mode == "closed-preparation" {
                anyhow::bail!("closed preparation cannot run schema migrations");
            }
            db::run_migrations(&pool).await?;
            pool.close().await;
            return Ok(());
        }
        Some(command @ ("enable-binding" | "disable-binding" | "prepare-import")) => {
            if mode != "serving" {
                anyhow::bail!("binding enablement requires serving mode");
            }
            let binding = args
                .get(1)
                .and_then(|s| s.parse::<memory_protocol::Uuid>().ok())
                .ok_or_else(|| anyhow::anyhow!("binding id required"))?;
            let state = if command == "enable-binding" {
                let read_only = args.get(2).map(String::as_str) == Some("--read-only");
                serving::enable(&pool, binding, read_only).await?
            } else if command == "prepare-import" {
                serving::prepare_import(&pool, binding).await?
            } else {
                serving::disable(&pool, binding).await?
            };
            println!("{state}");
            pool.close().await;
            return Ok(());
        }
        // EX-30: the one-time code that sets the settings site's first password.
        Some("settings-setup-code") => {
            if mode == "closed-preparation" {
                anyhow::bail!("settings sign-in is unavailable during closed preparation");
            }
            let mut account = None;
            let mut reset = false;
            let mut rest = args[1..].iter();
            while let Some(arg) = rest.next() {
                match arg.as_str() {
                    "--reset" => reset = true,
                    "--account" => {
                        account = Some(
                            rest.next()
                                .and_then(|s| s.parse::<memory_protocol::Uuid>().ok())
                                .ok_or_else(|| anyhow::anyhow!("account id required"))?,
                        )
                    }
                    _ => anyhow::bail!("unknown settings-setup-code option"),
                }
            }
            let issued = settings::issue_setup_code(&pool, account, reset).await?;
            println!("account: {}", issued.account_id);
            println!("setup code: {}", issued.code);
            println!("expires in {} minutes", issued.expires_in_minutes);
            pool.close().await;
            return Ok(());
        }
        // EX-39: prepares a new install for the first-run guide: schema, the
        // owner account and the one-time code for the first password.
        // `--address` is for a server without a screen that already has an
        // HTTPS address in front of it: the first visit can then use it.
        Some("first-run") => {
            if mode != "serving" {
                anyhow::bail!("first-run requires serving mode");
            }
            let (mut site_address, mut agent_address) = (None, None);
            let mut rest = args[1..].iter();
            while let Some(arg) = rest.next() {
                let value = rest
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("first-run: an address is missing"))?;
                match arg.as_str() {
                    "--address" => site_address = Some(value.as_str()),
                    "--agent-address" => agent_address = Some(value.as_str()),
                    _ => anyhow::bail!(
                        "usage: memory-service first-run [--address https://NAME] [--agent-address https://NAME]"
                    ),
                }
            }
            if agent_address.is_some() && site_address.is_none() {
                anyhow::bail!("first-run: --agent-address needs --address");
            }
            let site = settings::SettingsConfig::from_env()?
                .map(|config| config.with_agent_listen(address));
            let done = settings::first_run(
                &pool,
                &site
                    .as_ref()
                    .map(|config| config.agent_url().to_owned())
                    .unwrap_or_else(|| format!("http://{address}")),
            )
            .await?;
            println!(
                "{}",
                if done.created {
                    "Memory is set up for its first owner."
                } else {
                    "This install already has its owner account."
                }
            );
            // After the account exists, so a refused address leaves a usable install.
            let added = match site_address {
                Some(origin) => Some(settings::preset_address(&pool, origin, agent_address).await?),
                None => None,
            };
            match &site {
                Some(config) => {
                    if let Some(added) = &added {
                        println!("Open: {added}");
                        println!(
                            "If Memory is already running, restart it once so it answers at that address."
                        );
                        println!("On this computer itself: {}", config.first_address());
                    } else {
                        println!("Open: {}", config.first_address());
                        // A server without a screen: the site answers on this
                        // computer only, so the first visit comes through SSH.
                        let port = config.listen.port();
                        println!(
                            "From another computer: run \"ssh -L {port}:127.0.0.1:{port} YOU@THIS-SERVER\" there, then open the same address."
                        );
                    }
                }
                None => println!(
                    "The settings site is off. Start Memory with TRICKTIC_MEMORY_SETTINGS=on to open it."
                ),
            }
            match done.setup {
                Some(code) => {
                    println!("Setup code: {}", code.code);
                    println!(
                        "The code works once, for {} minutes. Run this command again for a new one.",
                        code.expires_in_minutes
                    );
                }
                None => println!("A password is already set. Sign in with it."),
            }
            pool.close().await;
            return Ok(());
        }
        Some(_) => anyhow::bail!("unknown command"),
        None => {}
    }
    // EX-187: recorded provider answers, accepted only on the disposable
    // test database (benchmark runs on a copy).
    use tricktic_memory::memory::providers::registry::tape;
    if let Some(mode) = tape::configure(std::env::var(tape::VARIABLE).ok().as_deref(), &url)? {
        eprintln!("memory_provider_tape {{\"mode\":\"{mode:?}\"}}");
    }
    let context = if mode == "owned-fixture" {
        RuntimeAuthority::owned_fixture(pool.clone())
    } else if mode == "serving" {
        RuntimeAuthority::serving(pool.clone())
    } else {
        let path = std::env::var_os("TRICKTIC_MEMORY_CLOSED_PROFILE")
            .ok_or_else(|| anyhow::anyhow!("closed preparation profile missing"))?;
        let operator_uid: u32 = std::env::var("TRICKTIC_MEMORY_ROSTER_OPERATOR_UID")
            .ok()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| anyhow::anyhow!("closed preparation operator identity missing"))?;
        preparation_profile::load(pool.clone(), std::path::Path::new(&path), operator_uid)
            .map_err(|_| anyhow::anyhow!("closed preparation configuration rejected"))?
    };
    let mut authority = Authority::with_context(context);
    if let Some(profile) = std::env::var_os("TRICKTIC_MEMORY_SERVICE_PROFILE") {
        if mode == "closed-preparation" {
            anyhow::bail!("provider profile unavailable during closed preparation");
        }
        authority = authority.with_fixture_profile(std::path::Path::new(&profile))?;
    }
    // EX-67: reference refresh is offered only when the host configured which
    // checkouts the bindings index; the worker reads the same file.
    if let Some(checkouts) = reference::checkouts::Checkouts::from_env()
        .map_err(|_| anyhow::anyhow!("reference checkout configuration rejected"))?
    {
        if mode == "closed-preparation" {
            anyhow::bail!("reference refresh unavailable during closed preparation");
        }
        authority = authority
            .with_references(checkouts)
            .map_err(|_| anyhow::anyhow!("reference worker unavailable"))?;
    }
    // EX-30: the settings site has its own listener and router; off unless
    // configured. The agent and ADE router below never serves its routes.
    // EX-36: it serves the pages and the account settings API, which needs
    // the provider profile loaded above to change accounts or models.
    let site = match settings::SettingsConfig::from_env()? {
        Some(_) if mode == "closed-preparation" => {
            anyhow::bail!("settings site unavailable during closed preparation")
        }
        Some(config) => {
            let listener = tokio::net::TcpListener::bind(config.listen).await?;
            Some((
                listener,
                authority.settings(config.with_agent_listen(address)),
            ))
        }
        None => None,
    };
    let agents = authority.router();
    let site = match site {
        Some((listener, site)) => {
            let router = site.clone().router();
            // EX-39: the address the owner chose in the site, if any.
            site.open_address(router.clone(), agents.clone()).await;
            Some((listener, router))
        }
        None => None,
    };
    // EX-187: connections and provider clients are ready before the first lookup.
    let warm = tricktic_memory::memory::service::warmup::warm_up(&pool).await;
    eprintln!("memory_warmup {warm}");
    let listener = tokio::net::TcpListener::bind(address).await?;
    let shutdown = || async {
        let _ = tokio::signal::ctrl_c().await;
    };
    let api = axum::serve(listener, agents).with_graceful_shutdown(shutdown());
    match site {
        Some((listener, router)) => {
            let site = axum::serve(listener, router).with_graceful_shutdown(shutdown());
            tokio::try_join!(async { api.await }, async { site.await })?;
        }
        None => api.await?,
    }
    pool.close().await;
    Ok(())
}
