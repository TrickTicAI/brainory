//! Explicitly opted-in worker: owned fixtures, or real operator-enabled
//! bindings in `serving` mode. Does not migrate.
#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> anyhow::Result<()> {
    let serving = match std::env::var("REMOTE_SESSION_MEMORY_WORKER_MODE").as_deref() {
        Ok("owned-fixture") => false,
        Ok("serving") => true,
        _ => anyhow::bail!("memory worker requires explicit owned-fixture or serving mode"),
    };
    let url = std::env::var("REMOTE_SESSION_MEMORY_DATABASE_URL")
        .map_err(|_| anyhow::anyhow!("dedicated memory database configuration missing"))?;
    let worker = match std::env::var_os("TRICKTIC_MEMORY_WORKER_PROFILE") {
        Some(path) => {
            tricktic_memory::memory::jobs::startup::connect_learning_with(
                &url,
                std::path::Path::new(&path),
                serving,
            )
            .await
        }
        None => tricktic_memory::memory::jobs::startup::connect_with(&url, serving).await,
    }
    .map_err(|_| anyhow::anyhow!("memory worker configuration or connection unavailable"))?;
    tricktic_memory::memory::jobs::startup::run(worker).await?;
    Ok(())
}
