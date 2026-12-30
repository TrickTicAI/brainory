//! Scratch databases for tests. Each is created on the disposable test server,
//! removed when its owner is dropped (also while a failing test unwinds), and
//! swept at the start of a later run when its own run was killed.
use memory_protocol::Uuid;
use sqlx::{postgres::PgConnectOptions, Connection, PgConnection};
use std::{
    str::FromStr,
    sync::{mpsc, OnceLock},
};
use tokio::sync::{mpsc as inbox, oneshot};

// memscratch_<run, 16 hex>_<area>_<nonce, 16 hex>; nothing else is ever dropped.
const PREFIX: &str = "memscratch_";
const CONTAINER: &str = "tricktic-mem-test-";

/// A scratch database that lives exactly as long as this value.
pub(crate) struct ScratchDatabase {
    name: String,
    url: String,
}
impl ScratchDatabase {
    /// An empty database; `area` (lowercase letters) names the tests that own it.
    pub(crate) async fn create(area: &'static str) -> Self {
        let (reply, created) = oneshot::channel();
        let (name, url) = ask(Request::Create(area, reply), created)
            .await
            .expect("scratch database required");
        Self { name, url }
    }
    /// A migrated database and a pool on it.
    pub(crate) async fn migrated(area: &'static str) -> (super::PgPool, Self) {
        let scratch = Self::create(area).await;
        let pool = super::connect_url(&scratch.url).await.unwrap();
        super::run_migrations(&pool).await.unwrap();
        (pool, scratch)
    }
    pub(crate) fn url(&self) -> &str {
        &self.url
    }
}
impl Drop for ScratchDatabase {
    fn drop(&mut self) {
        let (reply, removed) = mpsc::channel();
        let outcome = lease()
            .and_then(|lease| {
                lease
                    .send(Request::Remove(self.name.clone(), reply))
                    .map_err(|_| STOPPED.to_string())
            })
            .and_then(|()| removed.recv().unwrap_or_else(|_| Err(STOPPED.into())));
        // A leak fails its test; one that is already failing only reports it.
        // Either way the next run's sweep removes what is left.
        if let Err(error) = outcome {
            if std::thread::panicking() {
                eprintln!("scratch database {} was not removed: {error}", self.name);
            } else {
                panic!("scratch database {} was not removed: {error}", self.name);
            }
        }
    }
}

const STOPPED: &str = "scratch database service stopped";
type Reply<T> = Result<T, String>;
enum Request {
    Create(&'static str, oneshot::Sender<Reply<(String, String)>>),
    Remove(String, mpsc::Sender<Reply<()>>),
    Sweep(oneshot::Sender<Reply<Vec<String>>>),
}
async fn ask<T>(request: Request, reply: oneshot::Receiver<Reply<T>>) -> Reply<T> {
    lease()?.send(request).map_err(|_| STOPPED.to_string())?;
    reply.await.map_err(|_| STOPPED.to_string())?
}

/// This process's run: one creator connection on its own thread, alive until
/// the process ends. Its advisory lock tells a later run's sweep that this
/// run's databases are still in use; a killed process loses the lock.
fn lease() -> Result<&'static inbox::UnboundedSender<Request>, String> {
    static LEASE: OnceLock<Reply<inbox::UnboundedSender<Request>>> = OnceLock::new();
    LEASE
        .get_or_init(|| {
            let (ready, opened) = mpsc::channel();
            std::thread::Builder::new()
                .name("scratch-databases".into())
                .spawn(move || {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("scratch database runtime");
                    runtime.block_on(async move {
                        let mut run = match Run::open().await {
                            Ok(run) => run,
                            Err(error) => return drop(ready.send(Err(error.to_string()))),
                        };
                        let (requests, mut pending) = inbox::unbounded_channel();
                        let _ = ready.send(Ok(requests));
                        while let Some(request) = pending.recv().await {
                            run.serve(request).await;
                        }
                    });
                })
                .expect("scratch database thread");
            opened.recv().unwrap_or_else(|_| Err(STOPPED.into()))
        })
        .as_ref()
        .map_err(Clone::clone)
}

struct Run {
    token: i64,
    server: String,
    container: String,
    admin: PgConnection,
}
impl Run {
    async fn open() -> anyhow::Result<Self> {
        let base = std::env::var("REMOTE_SESSION_TEST_DATABASE_URL")
            .map_err(|_| anyhow::anyhow!("isolated creator database required"))?;
        let container = std::env::var("TRICKTIC_TEST_CONTAINER").unwrap_or_default();
        if let Some(reason) = refusal(&container, &base) {
            anyhow::bail!(reason);
        }
        let (server, _) = base.rsplit_once('/').expect("checked by refusal");
        let token = (nonce() >> 1) as i64;
        let admin = connect(server, &container, token).await?;
        let mut run = Self {
            token,
            server: server.into(),
            container,
            admin,
        };
        run.sweep().await?;
        Ok(run)
    }
    async fn serve(&mut self, request: Request) {
        let text = |error: anyhow::Error| error.to_string();
        match request {
            Request::Create(area, reply) => drop(reply.send(self.create(area).await.map_err(text))),
            Request::Remove(name, reply) => {
                drop(reply.send(self.remove(&name).await.map_err(text)))
            }
            Request::Sweep(reply) => drop(reply.send(self.sweep().await.map_err(text))),
        }
    }
    async fn admin(&mut self) -> anyhow::Result<&mut PgConnection> {
        if self.admin.ping().await.is_err() {
            // A lost connection also lost the run's lock; take both again.
            self.admin = connect(&self.server, &self.container, self.token).await?;
        }
        Ok(&mut self.admin)
    }
    async fn create(&mut self, area: &str) -> anyhow::Result<(String, String)> {
        let name = format!("{PREFIX}{:016x}_{area}_{:016x}", self.token, nonce());
        anyhow::ensure!(
            name.len() <= 63 && run_of(&name) == Some(self.token),
            "scratch database area must be a few lowercase letters"
        );
        sqlx::query(&format!("CREATE DATABASE \"{name}\""))
            .execute(self.admin().await?)
            .await?;
        let url = format!("{}/{name}", self.server);
        Ok((name, url))
    }
    async fn remove(&mut self, name: &str) -> anyhow::Result<()> {
        anyhow::ensure!(
            run_of(name) == Some(self.token),
            "not this run's scratch database"
        );
        drop_database(self.admin().await?, name).await
    }
    /// Removes scratch databases whose run no longer holds its lock.
    async fn sweep(&mut self) -> anyhow::Result<Vec<String>> {
        let own = self.token;
        let admin = self.admin().await?;
        let names: Vec<String> = sqlx::query_scalar(
            "SELECT datname::text FROM pg_database WHERE datname LIKE 'memscratch\\_%' ORDER BY 1",
        )
        .fetch_all(&mut *admin)
        .await?;
        let mut removed = Vec::new();
        for name in names {
            let Some(run) = run_of(&name).filter(|run| *run != own) else {
                continue;
            };
            let ended: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
                .bind(run)
                .fetch_one(&mut *admin)
                .await?;
            if !ended {
                continue;
            }
            let dropped = drop_database(&mut *admin, &name).await;
            sqlx::query("SELECT pg_advisory_unlock($1)")
                .bind(run)
                .execute(&mut *admin)
                .await?;
            dropped?;
            removed.push(name);
        }
        Ok(removed)
    }
}

/// Drops a scratch database whatever is still connected to it.
async fn drop_database(admin: &mut PgConnection, name: &str) -> anyhow::Result<()> {
    // FORCE ends a failing test's connections, but refuses outright while an
    // autovacuum worker, which the test role may not end, is in the database.
    let forced = sqlx::query(&format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"))
        .execute(&mut *admin)
        .await;
    match forced {
        Ok(_) => Ok(()),
        Err(_) => evict_and_drop(admin, name).await,
    }
}
/// Ends this role's connections, then drops plainly: a plain DROP stops
/// autovacuum itself and waits for ended connections to go.
async fn evict_and_drop(admin: &mut PgConnection, name: &str) -> anyhow::Result<()> {
    let mut attempts = 0;
    loop {
        sqlx::query(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
             WHERE datname=$1 AND usename=current_user AND pid<>pg_backend_pid()",
        )
        .bind(name)
        .execute(&mut *admin)
        .await?;
        let dropped = sqlx::query(&format!("DROP DATABASE IF EXISTS \"{name}\""))
            .execute(&mut *admin)
            .await;
        attempts += 1;
        match dropped {
            Ok(_) => return Ok(()),
            // A pool may reconnect between the two statements.
            Err(_) if attempts < 5 => continue,
            Err(error) => return Err(error.into()),
        }
    }
}

/// The creator connection, only on the server that names `container` as its
/// own, holding the run's lock.
async fn connect(server: &str, container: &str, token: i64) -> anyhow::Result<PgConnection> {
    let mut admin = PgConnection::connect(&format!("{server}/postgres"))
        .await
        .map_err(|_| anyhow::anyhow!("scratch database server unavailable"))?;
    let marker: Option<String> =
        sqlx::query_scalar("SELECT current_setting('tricktic.scratch_container', true)")
            .fetch_one(&mut admin)
            .await?;
    anyhow::ensure!(
        marker.as_deref() == Some(container),
        "refused: the server is not this run's disposable test container"
    );
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(token)
        .execute(&mut admin)
        .await?;
    Ok(admin)
}

/// Why this process may not create or drop scratch databases at `url`: only
/// the launcher's container, on loopback, as its creator-only test role.
fn refusal(container: &str, url: &str) -> Option<&'static str> {
    let id = container.strip_prefix(CONTAINER).unwrap_or_default();
    if id.len() != 16 || !lower_hex(id) {
        return Some("refused: no disposable test container owns this run");
    }
    let Ok(options) = PgConnectOptions::from_str(url) else {
        return Some("refused: the test database address is not a database URL");
    };
    let scratch = options.get_host() == "127.0.0.1"
        && options.get_username() == "memory_test"
        && options.get_database() == Some("memory_test")
        && url.rsplit_once('/').is_some();
    (!scratch).then_some("refused: the test database is not the disposable container's")
}

/// The run that owns a scratch database name; `None` for every other name.
fn run_of(name: &str) -> Option<i64> {
    let (run, rest) = name.strip_prefix(PREFIX)?.split_at_checked(16)?;
    let (area, nonce) = rest.strip_prefix('_')?.rsplit_once('_')?;
    let named = !area.is_empty() && area.bytes().all(|byte| byte.is_ascii_lowercase());
    (lower_hex(run) && nonce.len() == 16 && lower_hex(nonce) && named)
        .then(|| i64::from_str_radix(run, 16).ok())?
}
fn lower_hex(text: &str) -> bool {
    text.bytes()
        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}
fn nonce() -> u64 {
    Uuid::new_v4().as_u128() as u64
}

mod tests;

/// How many sessions wait for this one to end its transaction, directly or
/// behind another waiting session. Tests wait for this instead of for a time.
pub(crate) async fn waiting_behind(pool: &super::PgPool, pid: i32) -> i64 {
    sqlx::query_scalar("WITH RECURSIVE waiting(pid) AS (SELECT $1::int UNION SELECT a.pid FROM pg_stat_activity a JOIN waiting w ON w.pid=ANY(pg_blocking_pids(a.pid)) WHERE a.datname=current_database()) SELECT count(*)-1 FROM waiting")
        .bind(pid)
        .fetch_one(pool)
        .await
        .unwrap()
}
/// Runs `other` until it waits for the session `pid`, then `release` beside it. A test fails
/// here, and does not hang, when `other` ends without having waited.
pub(crate) async fn once_waiting<T, R>(
    pool: &super::PgPool,
    pid: i32,
    other: impl std::future::Future<Output = T>,
    release: impl std::future::Future<Output = R>,
) -> (T, R) {
    let mut other = std::pin::pin!(other);
    let waits = async {
        while waiting_behind(pool, pid).await == 0 {
            tokio::task::yield_now().await;
        }
    };
    tokio::select! {
        _ = &mut other => panic!("the other side ended without waiting"),
        () = waits => {}
    }
    tokio::join!(other, release)
}
/// Whether the session that holds this transaction lock itself waits for
/// another one, so that everyone who wants the lock waits for that one too.
pub(crate) async fn holder_waits(pool: &super::PgPool, lock: String) -> bool {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_locks l WHERE l.locktype='advisory' AND l.objsubid=1 AND l.granted AND l.database=(SELECT oid FROM pg_database WHERE datname=current_database()) AND ((l.classid::bigint<<32)|l.objid::bigint)=hashtextextended($1,24024) AND cardinality(pg_blocking_pids(l.pid))>0)")
        .bind(lock)
        .fetch_one(pool)
        .await
        .unwrap()
}
