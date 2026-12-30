//! Internal driver for scripts/ops/owner-corrections-backfill.py.
use tricktic_memory::{db, memory::jobs::processing::consolidation::owner};

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let mode = args.next().ok_or_else(|| anyhow::anyhow!("missing mode"))?;
    let id = args
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| anyhow::anyhow!("missing receipt"))?;
    let pool = db::connect_url(&std::env::var("TRICKTIC_MEMORY_DATABASE_URL")?)
        .await
        .map_err(|_| anyhow::anyhow!("store unavailable"))?;
    let input =
        serde_json::from_reader(std::io::stdin()).map_err(|_| anyhow::anyhow!("invalid plan"))?;
    println!("{}", owner::run(&pool, &mode, id, input).await?);
    Ok(())
}
