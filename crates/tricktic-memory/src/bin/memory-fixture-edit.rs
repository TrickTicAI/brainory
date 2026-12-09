//! Exercise owner curation only in the migration drill's disposable target.
//! Private output is consumed by the reverse-mapping rehearsal, never stdout.
use anyhow::{anyhow, bail, Result};
use memory_protocol::{
    memory::{Fence, Scope},
    Uuid,
};
use serde::Deserialize;
use std::{
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};
use tricktic_memory::{
    db,
    memory::store::items::{AuthoritySelection, Edit, ItemStore},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Principal {
    scope: Scope,
    fence: Fence,
}
#[path = "memory-fixture-edit/creation.rs"]
mod creation;

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<()> {
    if std::env::var("TRICKTIC_MEMORY_MODE").as_deref() != Ok("owned-fixture") {
        bail!("disposable migration fixture required");
    }
    let container = std::env::var("TRICKTIC_TEST_CONTAINER").unwrap_or_default();
    if !regex::Regex::new(r"^tricktic-mem-test-[0-9a-f]{16}$")?.is_match(&container) {
        bail!("disposable wrapper identity required");
    }
    let args: Vec<_> = std::env::args_os().collect();
    if args.len() != 3 {
        bail!("usage: memory-fixture-edit PRINCIPAL_FILE PRIVATE_OUTPUT");
    }
    let input = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(Path::new(&args[1]))
        .map_err(|_| anyhow!("private fixture principal unavailable"))?;
    let metadata = input.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.nlink() != 1
        || metadata.permissions().mode() & 0o077 != 0
        || metadata.len() > 256 * 1024
    {
        bail!("private bounded principal required");
    }
    let mut bytes = Vec::new();
    input.take(256 * 1024 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > 256 * 1024 {
        bail!("principal exceeds bound");
    }
    let p: Principal =
        serde_json::from_slice(&bytes).map_err(|_| anyhow!("invalid fixture principal"))?;
    if p.scope.upstream_owner_id != "user_migrate_fixture" {
        bail!("synthetic migration owner required");
    }
    let url = std::env::var("TRICKTIC_MEMORY_DATABASE_URL")
        .map_err(|_| anyhow!("fixture configuration missing"))?;
    let parsed = reqwest::Url::parse(&url).map_err(|_| anyhow!("invalid fixture configuration"))?;
    if parsed.host_str() != Some("127.0.0.1")
        || !regex::Regex::new(r"^/mem03_target_[0-9a-f]{16}$")?.is_match(parsed.path())
    {
        bail!("disposable native target required");
    }
    let pool = db::connect_url(&url).await?;
    let store = ItemStore::new(pool.clone(), AuthoritySelection::OwnedFixture);
    let mut current_id = "mem_migrate_new".to_owned();
    let mut edits = Vec::new();
    for (index, content) in [
        "Synthetic owner correction after switch é 😀",
        "Synthetic second owner correction after switch é 😀",
    ]
    .into_iter()
    .enumerate()
    {
        let before = store.detail(&p.scope, &p.fence, &current_id).await?;
        let mut replacement = before.record.clone();
        replacement.content = content.into();
        let edit = Edit {
            expected_revision: before.record.revision,
            replacement,
            applicability_confirmation: None,
        };
        let request = Uuid::new_v4();
        let idempotency = format!("fixture-post-switch-edit-{index}");
        let receipt = store
            .edit(
                &p.scope,
                &p.fence,
                &before.record.id,
                request,
                &idempotency,
                edit.clone(),
            )
            .await?;
        let retry = store
            .edit(
                &p.scope,
                &p.fence,
                &before.record.id,
                request,
                &idempotency,
                edit,
            )
            .await?;
        if receipt.item_id != retry.item_id || receipt.receipt_id != retry.receipt_id {
            bail!("lost-response replay created another revision");
        }
        let current = store.detail(&p.scope, &p.fence, &receipt.item_id).await?;
        let previous = store.detail(&p.scope, &p.fence, &before.record.id).await?;
        current_id = receipt.item_id;
        edits.push(serde_json::json!({"before":before,"previous":previous,"current":current,
            "actor_id":p.scope.actor_id,"receipt_id":receipt.receipt_id,"target_frozen":true,"production_ready":false}));
    }
    let creation = creation::create(&store, &pool, &p).await?;
    // A durable target freeze precedes any reverse write in the source restore.
    // Owner management works while Off, so revoke the fixture grant as well.
    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE memory_facade_grants SET revoked_at=now() WHERE binding_id=$1")
        .bind(p.scope.binding_id)
        .execute(&mut *tx)
        .await
        .map_err(|_| anyhow!("fixture freeze failed"))?;
    sqlx::query("UPDATE memory_item_store_state SET restore_ready=false WHERE binding_id=$1 AND fixture_only AND mode='off' AND paused")
        .bind(p.scope.binding_id).execute(&mut *tx).await.map_err(|_| anyhow!("fixture freeze failed"))?;
    tx.commit()
        .await
        .map_err(|_| anyhow!("fixture freeze failed"))?;
    if store.detail(&p.scope, &p.fence, &current_id).await.is_ok() {
        bail!("fixture authority did not freeze");
    }
    let mut output = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(Path::new(&args[2]))
        .map_err(|_| anyhow!("private fixture output unavailable"))?;
    output.write_all(&serde_json::to_vec(&serde_json::json!({
        "contract_version":"tricktic.memory.reverse_owner_changes.v1", "edits":edits,"creation":creation,
        "target_frozen":true,"production_ready":false
    }))?)?;
    output.sync_all()?;
    pool.close().await;
    println!("{{\"owner_edits_and_retries\":2,\"target_frozen\":true,\"production_ready\":false}}");
    Ok(())
}
