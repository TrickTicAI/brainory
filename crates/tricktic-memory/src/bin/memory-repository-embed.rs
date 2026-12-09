//! Private stdin/stdout adapter for the repository indexer. Never prints
//! source text, credentials or upstream errors. Only the Voyage route is bound.
use anyhow::{ensure, Context};
use memory_protocol::Uuid;
use serde::Deserialize;
use sqlx::PgPool;
use std::{
    env,
    io::{BufRead, Write},
    path::PathBuf,
};
use tricktic_memory::memory::{
    jobs::startup::repository_custody,
    providers::{embeddings::repository::Spend, registry::Providers},
    runtime_authority::RuntimeAuthority,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    account: Uuid,
    repo: String,
    texts: Vec<String>,
}
#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        let reason = error
            .downcast_ref::<tricktic_memory::memory::providers::registry::Error>()
            .map_or(
                "operator configuration, assignment or input unavailable".to_owned(),
                |e| e.to_string(),
            );
        eprintln!("Repository embedding stopped: {reason}");
        std::process::exit(1);
    }
}
async fn run() -> anyhow::Result<()> {
    let db = PgPool::connect(&env::var("TRICKTIC_MEMORY_DATABASE_URL")?).await?;
    let profile = PathBuf::from(
        env::var_os("TRICKTIC_MEMORY_SERVICE_PROFILE").context("operator profile missing")?,
    );
    let custody = repository_custody(&profile)?;
    let dir = PathBuf::from(env::var_os("HOME").context("no operator home")?)
        .join(".local/state/tricktic-memory/repository-library");
    std::fs::create_dir_all(&dir)?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    let budget = Spend::open(&dir.join("search-spend-v1.sqlite")).await?;
    let registry =
        Providers::for_repository_library(RuntimeAuthority::serving(db), custody, budget);
    let mut line = String::new();
    loop {
        line.clear();
        use std::io::Read;
        let n = std::io::stdin().lock().take(70000).read_line(&mut line)?;
        if n == 0 {
            break;
        }
        ensure!(line.ends_with('\n'), "oversize batch");
        let batch: Batch = serde_json::from_str(&line)?;
        let result = registry
            .repository_embeddings(batch.account, &batch.repo, batch.texts)
            .await?;
        let mut out = std::io::stdout().lock();
        serde_json::to_writer(&mut out, &result)?;
        writeln!(out)?;
        out.flush()?;
    }
    Ok(())
}
