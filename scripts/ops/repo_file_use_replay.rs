//! Counts-only companion to repo-file-use-replay.py.
use sqlx::{Connection, PgConnection};
use tricktic_memory::memory::retrieval::replay::replay_file_use;

#[tokio::main]
async fn main() -> std::process::ExitCode {
    if let Ok(counts) = run().await {
        println!("{counts}");
        std::process::ExitCode::SUCCESS
    } else {
        eprintln!("Read-only replay failed.");
        std::process::ExitCode::FAILURE
    }
}

async fn run() -> anyhow::Result<serde_json::Value> {
    let directory = std::env::args_os()
        .nth(1)
        .ok_or_else(|| anyhow::anyhow!("missing library"))?;
    let cases = serde_json::from_reader(std::io::stdin().lock())?;
    let mut pg = PgConnection::connect(&std::env::var("REPLAY_DATABASE_URL")?).await?;
    replay_file_use(&mut pg, std::path::Path::new(&directory), cases).await
}
