//! Functional tests advance only the hypothesized delay, never host I/O time.
/// Holding this sender keeps a blocking task alive, inhibiting Tokio's automatic
/// clock advance during external PostgreSQL I/O. Drop releases it even on panic.
pub(in crate::memory) async fn pause() -> std::sync::mpsc::Sender<()> {
    let (release, wait) = std::sync::mpsc::channel();
    let (ready, started) = tokio::sync::oneshot::channel();
    tokio::task::spawn_blocking(move || {
        let _ = ready.send(());
        let _ = wait.recv();
    });
    started.await.unwrap();
    tokio::time::pause();
    release
}

tokio::task_local! {
    /// The present of one recall, for a memory whose time runs out during it.
    pub(in crate::memory) static NOW: std::sync::Arc<std::sync::Mutex<time::OffsetDateTime>>;
}
