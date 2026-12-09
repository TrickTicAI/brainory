use super::*;
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
};
const LIMIT: u64 = 64 * 1024;
pub(super) fn private(path: &Path) -> Result<Vec<u8>> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.nlink() != 1
        || meta.permissions().mode() & 0o077 != 0
        || meta.len() > LIMIT
    {
        bail!("private fixture input required");
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() > LIMIT as usize {
        bail!("fixture input exceeds bound");
    }
    Ok(bytes)
}
pub(super) fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    if bytes.len() > LIMIT as usize {
        bail!("fixture output exceeds bound");
    }
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::File::open(parent)?.sync_all()?;
    Ok(())
}
pub(super) fn hash(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
pub(super) fn digest(bytes: &[u8], expected: &str) -> Result<()> {
    if expected.len() != 64
        || !expected.bytes().all(|b| b.is_ascii_hexdigit())
        || hash(bytes) != expected
    {
        bail!("independent fixture receipt differs");
    }
    Ok(())
}
pub(super) async fn connect(p: &Principal) -> Result<PgPool> {
    if std::env::var("TRICKTIC_MEMORY_MODE").as_deref() != Ok("owned-fixture")
        || !regex::Regex::new(r"^tricktic-mem-test-[0-9a-f]{16}$")?
            .is_match(&std::env::var("TRICKTIC_TEST_CONTAINER").unwrap_or_default())
        || p.scope.upstream_owner_id != "user_migrate_fixture"
        || p.scope.scope_type != "global_user"
        || p.scope.repository_id.is_some()
        || p.scope.upstream_project_id != "user_migrate_fixture"
        || p.fence.mode != memory_protocol::memory::Mode::Off
        || !p.fence.paused
    {
        bail!("synthetic disposable principal required");
    }
    let url = std::env::var("TRICKTIC_MEMORY_DATABASE_URL")?;
    let parsed = reqwest::Url::parse(&url)?;
    if parsed.host_str() != Some("127.0.0.1")
        || parsed.username() != "memory_test"
        || !regex::Regex::new(r"^/mem03_target_[0-9a-f]{16}$")?.is_match(parsed.path())
    {
        bail!("disposable target required");
    }
    let pool = tricktic_memory::db::connect_url(&url).await?;
    let valid:bool=sqlx::query_scalar("SELECT current_user='memory_test' AND NOT r.rolsuper AND NOT r.rolbypassrls FROM pg_roles r WHERE r.rolname=current_user")
        .fetch_one(&pool).await?;
    if !valid {
        bail!("restricted fixture role required");
    }
    let bound:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_store_state s JOIN memory_facade_bindings b ON b.id=s.binding_id JOIN memory_facade_accounts a ON a.id=b.account_id JOIN memory_facade_authorities v ON v.id=a.authority_id WHERE b.id=$1 AND a.id=$2 AND v.id=$3 AND v.installation_id=$4 AND v.epoch=$5 AND a.upstream_owner_id='user_migrate_fixture' AND b.scope_type='global_user' AND b.repository_id IS NULL AND s.fixture_only)")
        .bind(p.scope.binding_id).bind(p.scope.tenant_id).bind(p.scope.authority_id).bind(p.scope.installation_id).bind(p.scope.authority_epoch).fetch_one(&pool).await?;
    if !bound {
        bail!("fixture logical identity differs");
    }
    closed(&pool).await?;
    Ok(pool)
}
pub(super) async fn closed(pool: &PgPool) -> Result<()> {
    let valid:bool=sqlx::query_scalar("SELECT (SELECT count(*)>0 AND bool_and(fixture_only AND mode='off' AND paused AND NOT restore_ready) FROM memory_item_store_state) AND NOT EXISTS(SELECT 1 FROM memory_facade_grants WHERE revoked_at IS NULL)")
        .fetch_one(pool).await?;
    if !valid {
        bail!("fixture writer not closed");
    }
    Ok(())
}
