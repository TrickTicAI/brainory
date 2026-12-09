//! Private stdin bootstrap; never accepts credentials in argv or reports SQL.
use anyhow::{ensure, Result};
use memory_protocol::Uuid;
use rand::RngCore;
use serde::Deserialize;
use serde_json::json;
use std::{
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use tricktic_memory::{
    auth::hash_secret,
    db,
    memory::{
        jobs::startup::configured_registry_with_context,
        providers::{credentials::Custody, registry::throwaway},
        runtime_authority::RuntimeAuthority,
        service::settings,
    },
};

/// The install whose model configuration is copied, read only.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    source_url: String,
    source_key: PathBuf,
    source_account: Uuid,
    source_binding: Uuid,
    /// The owner authorized this one run to use the Claude subscription login
    /// (EX-172). Absent or false: the login is not read, as before.
    #[serde(default)]
    claude_login: bool,
}
/// No install is read: named Claude subscription models with an invented
/// login, for a stand-in CLI (a recorded run's replay, or a test).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Invented {
    writer: String,
    judge: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    #[serde(default)]
    source: Option<Source>,
    #[serde(default)]
    invented: Option<Invented>,
    target_url: String,
    marker: String,
    directory: PathBuf,
    address: String,
    request_cap: u32,
    seconds: i64,
    /// The Claude CLI this install's worker runs. Required when Writer and
    /// Judge run on the Claude subscription, refused otherwise.
    #[serde(default)]
    claude_executable: Option<PathBuf>,
}
fn private_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    Ok(())
}
#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<()> {
    run().await.map_err(|_| anyhow::anyhow!("throwaway bootstrap failed; no source changes were made (details suppressed to protect keys)"))
}
async fn run() -> Result<()> {
    let mut bytes = Vec::new();
    std::io::stdin().take(65537).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 65536);
    let input: Input = serde_json::from_slice(&bytes)?;
    bytes.fill(0);
    ensure!((60..=14400).contains(&input.seconds));
    ensure!(input.directory.is_absolute());
    ensure!(input.source.is_some() != input.invented.is_some());
    let claude = input.invented.is_some() || input.source.as_ref().is_some_and(|s| s.claude_login);
    ensure!(
        claude == input.claude_executable.is_some()
            && input
                .claude_executable
                .as_deref()
                .is_none_or(Path::is_absolute)
    );
    // Before migrations or owner creation: only the newly labelled container
    // has this random server marker. A mistaken live target fails closed.
    let target = db::connect_url(&input.target_url).await?;
    let marker: Option<String> =
        sqlx::query_scalar("SELECT current_setting('tricktic.throwaway',true)")
            .fetch_one(&target)
            .await?;
    ensure!(marker.as_deref() == Some(&input.marker) && input.marker.len() == 32);
    let copied = match &input.source {
        Some(from) => {
            ensure!(from.source_key.is_absolute());
            let source = db::connect_url(&from.source_url).await?;
            let snapshot = throwaway::read(
                &source,
                from.source_account,
                from.source_binding,
                from.claude_login,
            )
            .await?;
            source.close().await;
            Some((snapshot, Custody::load(&from.source_key)?))
        }
        None => None,
    };
    let owner = settings::first_run(&target, &input.address).await?;
    ensure!(owner.created);
    let binding: Uuid = sqlx::query_scalar(
        "SELECT id FROM memory_facade_bindings WHERE account_id=$1 AND scope_type='global_user'",
    )
    .bind(owner.account_id)
    .fetch_one(&target)
    .await?;
    let mut key = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut key);
    let custody_path = input.directory.join("custody.key");
    private_write(&custody_path, &key)?;
    key.fill(0);
    let profile = |claude: Option<&Path>| {
        json!({
            "contract":"tricktic.memory.subscription-worker.v1", "custody_key":custody_path,
            "scratch_directory":input.directory.join("scratch"),
            "claude_subscription":if claude.is_some() { "personal" } else { "off" },
            "claude_executable":claude, "codex_executable":"/usr/bin/false"
        })
    };
    // The API never offers the Claude subscription: only the worker's profile
    // names the CLI, so only the worker can use the login.
    let profile_path = input.directory.join("profile.json");
    private_write(&profile_path, &serde_json::to_vec(&profile(None))?)?;
    let worker_profile = input.directory.join("worker-profile.json");
    private_write(
        &worker_profile,
        &serde_json::to_vec(&profile(input.claude_executable.as_deref()))?,
    )?;
    let (_, providers) = configured_registry_with_context(
        RuntimeAuthority::serving(target.clone()),
        &worker_profile,
    )?;
    let notices = match (copied, &input.invented) {
        (Some((snapshot, source_custody)), _) => {
            providers
                .import_throwaway(
                    snapshot,
                    &source_custody,
                    owner.account_id,
                    binding,
                    input.request_cap,
                )
                .await?
        }
        (None, Some(models)) => {
            providers
                .import_invented(
                    &models.writer,
                    &models.judge,
                    owner.account_id,
                    binding,
                    input.request_cap,
                )
                .await?
        }
        (None, None) => unreachable!("one of source and invented was required"),
    };
    let mut random = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut random);
    let token = format!("memhost_{}", hex::encode(random));
    random.fill(0);
    let credential = Uuid::new_v4();
    let expires: i64 = sqlx::query_scalar("INSERT INTO memory_host_credentials(id,account_id,token_hash,expires_at) VALUES($1,$2,$3,clock_timestamp()+($4::bigint * interval '1 second')) RETURNING extract(epoch FROM expires_at)::bigint")
        .bind(credential).bind(owner.account_id).bind(hash_secret(&token)).bind(input.seconds).fetch_one(&target).await?;
    private_write(
        &input.directory.join("client.json"),
        &serde_json::to_vec(
            &json!({"version":1,"url":input.address,"token":token,"credential_id":credential,"expires_at":expires}),
        )?,
    )?;
    for notice in notices {
        println!("{notice}");
    }
    target.close().await;
    Ok(())
}
