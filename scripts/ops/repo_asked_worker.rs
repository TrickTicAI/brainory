//! Private pipe between the question replay driver and the service library reader.
use std::io::{BufRead, Write};
use std::os::unix::fs::FileTypeExt;
use std::path::PathBuf;
use tricktic_memory::memory::retrieval::replay::replay_asked_leg;

#[tokio::main]
async fn main() -> std::process::ExitCode {
    if run().await.is_ok() {
        std::process::ExitCode::SUCCESS
    } else {
        eprintln!("Repository replay input or library unavailable.");
        std::process::ExitCode::FAILURE
    }
}

async fn run() -> anyhow::Result<()> {
    // Passages stay in the driver's private pipe. Never dump them to a terminal.
    anyhow::ensure!(std::fs::metadata("/dev/stdout")?.file_type().is_fifo());
    let library = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .ok_or_else(|| anyhow::anyhow!("missing library"))?,
    );
    let mut output = std::io::BufWriter::new(std::io::stdout().lock());
    for line in std::io::stdin().lock().lines() {
        let leg = serde_json::from_str(&line?)?;
        let hits = replay_asked_leg(&library, leg).await?;
        serde_json::to_writer(&mut output, &hits)?;
        writeln!(output)?;
        output.flush()?;
    }
    Ok(())
}
