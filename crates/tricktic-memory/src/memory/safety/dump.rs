//! The operator script's proven method (`scripts/dev/memory-backup.py`), run by
//! the worker: credentials only in libpq environment variables, a private
//! directory and the script's own lock file, a custom-format pg_dump that
//! pg_restore must list, a SHA-256 digest, fsync, and publication by rename
//! with the script's manifest. Added here: row counts taken in the dump's own
//! snapshot, which a restore proof must reproduce exactly.
//!
//! Every failure is a short code; no database diagnostic, credential or
//! memory content is kept.
use super::Settings;
use percent_encoding::percent_decode_str;
use serde_json::{json, Value};
use sqlx::{postgres::PgConnectOptions, Connection, PgConnection};
use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Stdio,
    str::FromStr,
};

pub(super) type Step<T> = std::result::Result<T, &'static str>;

/// What a published archive is.
#[derive(Clone, Debug)]
pub(super) struct Archive {
    pub name: String,
    pub bytes: i64,
    pub digest: String,
    pub counts: Option<BTreeMap<String, i64>>,
    pub migration_head: Option<i64>,
}

/// libpq variables for a PostgreSQL URL, as the script builds them.
fn connection_env(url: &str, read_only: bool) -> Step<Vec<(String, String)>> {
    let parsed = reqwest::Url::parse(url).map_err(|_| "backup_database_invalid")?;
    let decode = |v: &str| {
        percent_decode_str(v)
            .decode_utf8()
            .map(|s| s.into_owned())
            .map_err(|_| "backup_database_invalid")
    };
    let database = parsed.path().trim_start_matches('/');
    let host = parsed.host_str().unwrap_or_default();
    if !matches!(parsed.scheme(), "postgres" | "postgresql")
        || host.is_empty()
        || database.is_empty()
    {
        return Err("backup_database_invalid");
    }
    let mut env = vec![
        (
            "PGHOST".into(),
            host.trim_start_matches('[').trim_end_matches(']').into(),
        ),
        ("PGPORT".into(), parsed.port().unwrap_or(5432).to_string()),
        ("PGDATABASE".into(), decode(database)?),
    ];
    if read_only {
        env.push((
            "PGOPTIONS".into(),
            "-c default_transaction_read_only=on -c statement_timeout=120000".into(),
        ));
    }
    if !parsed.username().is_empty() {
        env.push(("PGUSER".into(), decode(parsed.username())?));
    }
    if let Some(password) = parsed.password() {
        env.push(("PGPASSWORD".into(), decode(password)?));
    }
    for (key, value) in parsed.query_pairs() {
        if !matches!(
            key.as_ref(),
            "sslmode" | "sslrootcert" | "sslcert" | "sslkey" | "connect_timeout"
        ) {
            return Err("backup_database_invalid");
        }
        env.push((format!("PG{}", key.to_uppercase()), value.into_owned()));
    }
    Ok(env)
}

async fn connect(url: &str, database: Option<&str>, read_only: bool) -> Step<PgConnection> {
    let mut options = PgConnectOptions::from_str(url).map_err(|_| "backup_database_invalid")?;
    if let Some(name) = database {
        options = options.database(name);
    }
    if read_only {
        options = options.options([("default_transaction_read_only", "on")]);
    }
    PgConnection::connect_with(&options)
        .await
        .map_err(|_| "backup_database_unavailable")
}

/// Runs one PostgreSQL client tool. Standard output and input are files.
async fn run(
    settings: &Settings,
    tool: &str,
    args: &[&str],
    env: &[(String, String)],
    stdin: Option<File>,
    stdout: Option<File>,
    code: &'static str,
) -> Step<()> {
    let program = settings
        .tools
        .as_ref()
        .map(|d| d.join(tool))
        .unwrap_or_else(|| PathBuf::from(tool));
    let mut command = tokio::process::Command::new(program);
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("PG") {
            command.env_remove(key);
        }
    }
    command
        .args(args)
        .envs(env.iter().map(|(k, v)| (k, v)))
        .stdin(stdin.map_or_else(Stdio::null, Stdio::from))
        .stdout(stdout.map_or_else(Stdio::null, Stdio::from))
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = command
        .spawn()
        .map_err(|_| "backup_tools_missing")?
        .wait_with_output()
        .await
        .map_err(|_| code)?;
    if !output.status.success() {
        // Diagnostics can quote data; only tests may see them.
        #[cfg(test)]
        eprintln!("{tool}: {}", String::from_utf8_lossy(&output.stderr));
        return Err(code);
    }
    Ok(())
}

/// The directory must be private (0700), owned by this user and no symlink.
pub(super) fn private_directory(directory: &Path) -> Step<()> {
    if !directory.exists() {
        std::fs::create_dir_all(directory).map_err(|_| "backup_directory_unavailable")?;
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))
            .map_err(|_| "backup_directory_unavailable")?;
    }
    let meta = std::fs::symlink_metadata(directory).map_err(|_| "backup_directory_unavailable")?;
    // SAFETY: geteuid has no arguments or preconditions.
    let euid = unsafe { libc::geteuid() };
    if !meta.is_dir() || meta.mode() & 0o077 != 0 || meta.uid() != euid {
        return Err("backup_directory_not_private");
    }
    Ok(())
}

/// The script's advisory lock: the service and the installed timer never
/// write the same directory at once.
pub(super) struct Lock(File);
pub(super) fn lock(directory: &Path) -> Step<Lock> {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(directory.join(".backup.lock"))
        .map_err(|_| "backup_directory_unavailable")?;
    use std::os::fd::AsRawFd;
    // SAFETY: flock on a file descriptor this function owns.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err("backup_busy");
    }
    Ok(Lock(file))
}
impl Drop for Lock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        // SAFETY: the descriptor is still open; closing it also unlocks.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Row counts of every public table, and the newest applied migration.
async fn census(
    conn: &mut PgConnection,
) -> std::result::Result<(BTreeMap<String, i64>, Option<i64>), sqlx::Error> {
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT tablename::text FROM pg_tables WHERE schemaname='public' ORDER BY 1",
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut counts = BTreeMap::new();
    for table in tables {
        let count: i64 =
            sqlx::query_scalar(&format!("SELECT count(*) FROM public.{}", quoted(&table)))
                .fetch_one(&mut *conn)
                .await?;
        counts.insert(table, count);
    }
    let head: Option<i64> = if counts.contains_key("_sqlx_migrations") {
        sqlx::query_scalar("SELECT max(version) FROM public._sqlx_migrations WHERE success")
            .fetch_one(&mut *conn)
            .await?
    } else {
        None
    };
    Ok((counts, head))
}

fn file_digest(path: &Path) -> Step<(String, i64)> {
    use sha2::Digest;
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|_| "archive_unavailable")?;
    let mut hasher = sha2::Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    let mut total = 0i64;
    loop {
        let read = file.read(&mut buffer).map_err(|_| "archive_unavailable")?;
        if read == 0 {
            break;
        }
        total += read as i64;
        hasher.update(&buffer[..read]);
    }
    Ok((hex::encode(hasher.finalize()), total))
}
pub(super) async fn digest(path: PathBuf) -> Step<(String, i64)> {
    tokio::task::spawn_blocking(move || file_digest(&path))
        .await
        .map_err(|_| "archive_unavailable")?
}

fn sync_directory(directory: &Path) -> Step<()> {
    File::open(directory)
        .and_then(|d| d.sync_all())
        .map_err(|_| "backup_publish_failed")
}

fn timestamp() -> String {
    let t = time::OffsetDateTime::now_utc();
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second()
    )
}

pub(super) fn valid_archive_name(name: &str) -> bool {
    regex::Regex::new(r"^memory-[0-9]{8}T[0-9]{6}Z-[0-9a-f]{32}\.dump$")
        .unwrap()
        .is_match(name)
}

/// One published archive and its manifest. The caller holds the lock.
pub(super) async fn backup(settings: &Settings, directory: &Path) -> Step<Archive> {
    let url = settings
        .database_url
        .as_deref()
        .ok_or("backup_database_unconfigured")?;
    let env = connection_env(url, true)?;
    // One snapshot for the counts and the dump: pg_dump imports it.
    let mut conn = connect(url, None, true).await?;
    let mut tx = conn
        .begin()
        .await
        .map_err(|_| "backup_database_unavailable")?;
    let snapshot: String = async {
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SET LOCAL statement_timeout='30min'")
            .execute(&mut *tx)
            .await?;
        sqlx::query_scalar("SELECT pg_export_snapshot()")
            .fetch_one(&mut *tx)
            .await
    }
    .await
    .map_err(|_| "backup_database_unavailable")?;
    let (counts, head) = census(&mut tx)
        .await
        .map_err(|_| "backup_database_unavailable")?;
    let stem = format!(
        "memory-{}-{}",
        timestamp(),
        memory_protocol::Uuid::new_v4().simple()
    );
    let pending = directory.join(format!("{stem}.pending"));
    let target = directory.join(format!("{stem}.dump"));
    let result = async {
        let output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&pending)
            .map_err(|_| "backup_directory_unavailable")?;
        run(
            settings,
            "pg_dump",
            &[
                "--format=custom",
                "--no-owner",
                "--no-acl",
                &format!("--snapshot={snapshot}"),
            ],
            &env,
            None,
            Some(output),
            "dump_failed",
        )
        .await?;
        File::open(&pending)
            .and_then(|f| f.sync_all())
            .map_err(|_| "dump_failed")?;
        // Fail closed on a truncated or malformed archive before publication.
        let input = File::open(&pending).map_err(|_| "dump_failed")?;
        run(
            settings,
            "pg_restore",
            &["--list"],
            &env,
            Some(input),
            None,
            "archive_unreadable",
        )
        .await?;
        let (digest, bytes) = digest(pending.clone()).await?;
        std::fs::rename(&pending, &target).map_err(|_| "backup_publish_failed")?;
        let manifest = json!({
            "version": 1,
            "created_at": stem[7..23],
            "archive": format!("{stem}.dump"),
            "sha256": digest,
            "bytes": bytes,
            "restore_verified": false,
            "source": "service",
            "table_counts": counts,
            "migration_head": head,
        });
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(directory.join(format!("{stem}.json")))
            .map_err(|_| "backup_publish_failed")?;
        file.write_all(manifest.to_string().as_bytes())
            .and_then(|_| file.sync_all())
            .map_err(|_| "backup_publish_failed")?;
        sync_directory(directory)?;
        Ok(Archive {
            name: format!("{stem}.dump"),
            bytes,
            digest,
            counts: Some(counts),
            migration_head: head,
        })
    }
    .await;
    let _ = std::fs::remove_file(&pending);
    let _ = tx.commit().await;
    result
}

/// An archive the operator script made, named by its manifest in the same
/// directory. Its bytes must still have the digest the manifest recorded.
pub(super) async fn recorded(directory: &Path, manifest: &str) -> Step<Archive> {
    let path = directory.join(manifest);
    let meta = std::fs::symlink_metadata(&path).map_err(|_| "manifest_missing")?;
    if !meta.is_file() || meta.len() > 64 * 1024 {
        return Err("manifest_invalid");
    }
    let parsed: Value =
        serde_json::from_slice(&std::fs::read(&path).map_err(|_| "manifest_missing")?)
            .map_err(|_| "manifest_invalid")?;
    let archive = parsed["archive"].as_str().unwrap_or_default().to_owned();
    let expected = parsed["sha256"].as_str().unwrap_or_default().to_owned();
    if !valid_archive_name(&archive)
        || expected.len() != 64
        || archive.trim_end_matches(".dump") != manifest.trim_end_matches(".json")
    {
        return Err("manifest_invalid");
    }
    let (digest, bytes) = self::digest(directory.join(&archive)).await?;
    if digest != expected || parsed["bytes"].as_i64() != Some(bytes) {
        return Err("archive_changed");
    }
    Ok(Archive {
        name: archive,
        bytes,
        digest,
        counts: parsed["table_counts"].as_object().map(|m| {
            m.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_i64()?)))
                .collect()
        }),
        migration_head: parsed["migration_head"].as_i64(),
    })
}

/// Restores the archive into a new database, checks it and drops it. Returns
/// the digest of the exact bytes restored and what was checked.
pub(super) async fn prove(
    settings: &Settings,
    directory: &Path,
    archive: &Archive,
    proof: &str,
) -> Step<(String, Value)> {
    let url = settings
        .restore_url
        .as_deref()
        .ok_or("restore_target_unconfigured")?;
    let path = directory.join(&archive.name);
    let (digest, _) = self::digest(path.clone()).await?;
    if digest != archive.digest {
        return Err("archive_changed");
    }
    let mut admin = connect(url, None, false)
        .await
        .map_err(|_| "restore_target_unavailable")?;
    let name = quoted(proof);
    sqlx::query(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
        .execute(&mut admin)
        .await
        .map_err(|_| "restore_target_unavailable")?;
    sqlx::query(&format!("CREATE DATABASE {name} TEMPLATE template1"))
        .execute(&mut admin)
        .await
        .map_err(|_| "restore_target_unavailable")?;
    let checked = async {
        let env = connection_env(url, false)?;
        let input = File::open(&path).map_err(|_| "archive_unavailable")?;
        run(
            settings,
            "pg_restore",
            &[
                "--dbname",
                proof,
                "--no-owner",
                "--no-acl",
                "--no-comments",
                "--exit-on-error",
            ],
            &env,
            Some(input),
            None,
            "restore_failed",
        )
        .await?;
        let mut restored = connect(url, Some(proof), true)
            .await
            .map_err(|_| "restore_failed")?;
        let (counts, head) = census(&mut restored).await.map_err(|_| "restore_failed")?;
        let _ = restored.close().await;
        if !counts.contains_key("memory_item_versions")
            || !counts.contains_key("memory_facade_accounts")
        {
            return Err("restore_mismatch");
        }
        let method = match &archive.counts {
            Some(expected) => {
                if *expected != counts || archive.migration_head != head {
                    return Err("restore_mismatch");
                }
                "row_counts"
            }
            None => "structure",
        };
        Ok(json!({
            "method": method,
            "tables_compared": counts.len(),
            "rows": counts.values().sum::<i64>(),
            "migration_head": head,
        }))
    }
    .await;
    let dropped = sqlx::query(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
        .execute(&mut admin)
        .await;
    let _ = admin.close().await;
    let checks = checked?;
    dropped.map_err(|_| "restore_cleanup_failed")?;
    Ok((digest, checks))
}

/// Removes one archive and its manifest.
pub(super) fn remove(directory: &Path, archive: &str) -> Step<()> {
    if !valid_archive_name(archive) {
        return Err("archive_unavailable");
    }
    let manifest = archive.trim_end_matches(".dump").to_owned() + ".json";
    for name in [archive.to_owned(), manifest] {
        match std::fs::remove_file(directory.join(name)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("retention_failed"),
        }
    }
    sync_directory(directory)
}

pub(super) fn manifest_path(directory: &Path, archive: &str) -> PathBuf {
    directory.join(archive.trim_end_matches(".dump").to_owned() + ".json")
}

#[cfg(test)]
pub(super) fn env_for_tests(url: &str) -> Step<Vec<(String, String)>> {
    connection_env(url, true)
}
