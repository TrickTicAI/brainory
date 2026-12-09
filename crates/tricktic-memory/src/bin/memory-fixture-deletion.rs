//! Post-backup deletion drill only. This is not a production ledger authority.
use anyhow::{anyhow, bail, Result};
use memory_protocol::{
    memory::{Fence, Scope},
    Uuid,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};
use tricktic_memory::{
    db,
    memory::store::items::{family::Selector, AuthoritySelection, Confirmation, ItemStore},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Principal {
    scope: Scope,
    fence: Fence,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ledger {
    contract: String,
    tenant: Uuid,
    binding: Uuid,
    job: Uuid,
    sequence: i64,
    lineage: Uuid,
    item: String,
}
fn private(path: &Path) -> Result<Vec<u8>> {
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let m = f.metadata()?;
    if !m.is_file()
        || m.uid() != unsafe { libc::geteuid() }
        || m.nlink() != 1
        || m.permissions().mode() & 0o077 != 0
        || m.len() > 256 * 1024
    {
        bail!("private bounded fixture input required");
    }
    let mut b = Vec::new();
    f.take(256 * 1024 + 1).read_to_end(&mut b)?;
    if b.len() > 256 * 1024 {
        bail!("fixture input exceeds bound");
    }
    Ok(b)
}
#[path = "memory-fixture-deletion/diagnostic.rs"]
mod diagnostic;
#[path = "memory-fixture-deletion/lifecycle.rs"]
mod lifecycle;
use diagnostic::At;
#[cfg(test)]
#[path = "memory-fixture-deletion/tests.rs"]
mod tests;

fn validate_receipt(
    ledger: &Ledger,
    p: &Principal,
    bytes: &[u8],
    expected_digest: &str,
    expected_head: Option<i64>,
) -> Result<()> {
    if expected_digest != hex::encode(Sha256::digest(bytes))
        || expected_head != Some(1)
        || ledger.sequence != 1
        || ledger.contract != "tricktic.memory.fixture-deletion.v1"
        || ledger.tenant != p.scope.tenant_id
        || ledger.binding != p.scope.binding_id
        || ledger.item != "mem_migrate_episode"
        || ledger.job.is_nil()
        || ledger.lineage.is_nil()
    {
        bail!("independent fixture deletion receipt differs");
    }
    Ok(())
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> std::process::ExitCode {
    match run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {}", diagnostic::render(error));
            std::process::ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<()> {
    if std::env::var("TRICKTIC_MEMORY_MODE").as_deref() != Ok("owned-fixture") {
        bail!("owned disposable fixture required");
    }
    let container = std::env::var("TRICKTIC_TEST_CONTAINER").unwrap_or_default();
    if !regex::Regex::new(r"^tricktic-mem-test-[0-9a-f]{16}$")?.is_match(&container) {
        bail!("disposable wrapper identity required");
    }
    let args: Vec<_> = std::env::args_os().collect();
    let erase = args.get(1).is_some_and(|a| a == "erase");
    let reconcile = args.get(1).is_some_and(|a| a == "reconcile");
    if !(erase && args.len() == 4 || reconcile && args.len() == 6) {
        bail!("usage: memory-fixture-deletion erase PRINCIPAL LEDGER | reconcile PRINCIPAL LEDGER SHA256 HEAD");
    }
    let mut p: Principal =
        serde_json::from_slice(&private(Path::new(&args[2])).at("principal")?).at("principal")?;
    if p.scope.upstream_owner_id != "user_migrate_fixture"
        || p.fence.mode != memory_protocol::memory::Mode::Off
        || !p.fence.paused
        || p.fence.deletion_watermark != 0
    {
        bail!("inactive synthetic baseline required");
    }
    let url = std::env::var("TRICKTIC_MEMORY_DATABASE_URL")
        .map_err(|_| anyhow!("fixture configuration missing"))?;
    let parsed = reqwest::Url::parse(&url).map_err(|_| anyhow!("invalid fixture configuration"))?;
    if parsed.host_str() != Some("127.0.0.1")
        || !regex::Regex::new(r"^/mem03_target_[0-9a-f]{16}$")?.is_match(parsed.path())
    {
        bail!("disposable native target required");
    }
    let pool = db::connect_url(&url).await.at("database_connect")?;
    let store = ItemStore::new(pool.clone(), AuthoritySelection::OwnedFixture);
    let frozen: bool = sqlx::query_scalar("SELECT fixture_only AND mode='off' AND paused FROM memory_item_store_state WHERE binding_id=$1")
        .bind(p.scope.binding_id).fetch_one(&pool).await.at("database_state")?;
    if !frozen {
        bail!("inactive fixture required");
    }
    let ledger_path = Path::new(&args[3]);
    if erase {
        let lineage: Uuid = sqlx::query_scalar("SELECT lineage_id FROM memory_item_versions WHERE tenant_id=$1 AND binding_id=$2 AND id='mem_migrate_episode' AND payload IS NOT NULL")
            .bind(p.scope.tenant_id).bind(p.scope.binding_id).fetch_one(&pool).await.at("item_lookup")?;
        let selector = Selector::Item {
            id: "mem_migrate_episode".into(),
        };
        let preview = store
            .preview_erasure(&p.scope, &p.fence, selector.clone())
            .await
            .at("preview")?;
        let job = Uuid::new_v4();
        let receipt = store
            .fence(
                &p.scope,
                &p.fence,
                selector,
                Confirmation {
                    preview_id: preview.id,
                    digest: preview.digest,
                },
                job,
                1,
            )
            .await
            .at("fence")?;
        if receipt.lineages != 1 {
            bail!("unexpected fixture erasure closure");
        }
        let ledger = Ledger {
            contract: "tricktic.memory.fixture-deletion.v1".into(),
            tenant: p.scope.tenant_id,
            binding: p.scope.binding_id,
            job,
            sequence: 1,
            lineage,
            item: "mem_migrate_episode".into(),
        };
        p.fence.deletion_watermark = 1;
        sqlx::query("UPDATE memory_item_store_state SET restore_ready=false WHERE binding_id=$1")
            .bind(p.scope.binding_id)
            .execute(&pool)
            .await
            .at("close_barrier")?;
        let bytes = serde_json::to_vec(&ledger)?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(ledger_path)
            .at("receipt_write")?;
        file.write_all(&bytes).at("receipt_write")?;
        file.sync_all().at("receipt_write")?;
        let families = lifecycle::clean(&pool, &store, &p, &ledger)
            .await
            .at("cleanup")?;
        if private(ledger_path).at("receipt_read")? != bytes {
            bail!("independent fixture receipt changed during cleanup");
        }
        println!(
            "{}",
            serde_json::json!({"fixture_deletion":true,"head":1,"sha256":hex::encode(Sha256::digest(&bytes)),"local_families":families,"restore_inactive":true,"global_recovery_complete":false,"unqualified_families":["D11.recovery_exports","D12.external_references"],"production_ready":false})
        );
    } else {
        let bytes = private(ledger_path).at("receipt_read")?;
        let expected_head = args[5].to_str().and_then(|s| s.parse::<i64>().ok());
        let ledger: Ledger = serde_json::from_slice(&bytes).at("receipt_read")?;
        validate_receipt(
            &ledger,
            &p,
            &bytes,
            args[4].to_str().unwrap_or(""),
            expected_head,
        )
        .at("receipt_verify")?;
        let mut tx = pool.begin().await.at("restore_state")?;
        let (head, ready): (i64, bool) = sqlx::query_as("SELECT deletion_watermark,restore_ready FROM memory_item_store_state WHERE binding_id=$1 FOR UPDATE")
            .bind(p.scope.binding_id).fetch_one(&mut *tx).await.at("restore_state")?;
        if ready || ![0, 1].contains(&head) {
            bail!("restore must be inactive before ledger reconciliation");
        }
        let lineage: Uuid = sqlx::query_scalar("SELECT lineage_id FROM memory_item_versions WHERE tenant_id=$1 AND binding_id=$2 AND id=$3")
            .bind(ledger.tenant).bind(ledger.binding).bind(&ledger.item).fetch_one(&mut *tx).await.at("restore_state")?;
        if lineage != ledger.lineage {
            bail!("restored identity differs from independent receipt");
        }
        let other: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE binding_id=$1 AND (job_id<>$2 OR lineage_id<>$3 OR ledger_seq<>1))")
            .bind(ledger.binding).bind(ledger.job).bind(ledger.lineage).fetch_one(&mut *tx).await.at("restore_state")?;
        if other {
            bail!("unexpected restored ledger");
        }
        // Only this fixture helper imports the independently held fixture receipt.
        // No production input, grant creation, or serving activation is accepted.
        sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id) VALUES($1,$2,$3,1,$4) ON CONFLICT DO NOTHING")
            .bind(ledger.tenant).bind(ledger.binding).bind(ledger.job).bind(ledger.lineage).execute(&mut *tx).await.at("restore_fence")?;
        sqlx::query("UPDATE memory_item_store_state SET deletion_watermark=1 WHERE binding_id=$1 AND deletion_watermark=0")
            .bind(ledger.binding).execute(&mut *tx).await.at("restore_fence")?;
        tx.commit().await.at("restore_commit")?;
        p.fence.deletion_watermark = 1;
        let families = lifecycle::clean(&pool, &store, &p, &ledger)
            .await
            .at("cleanup")?;
        if private(ledger_path).at("receipt_read")? != bytes {
            bail!("independent fixture receipt changed during cleanup");
        }
        validate_receipt(
            &ledger,
            &p,
            &bytes,
            args[4].to_str().unwrap_or(""),
            expected_head,
        )
        .at("receipt_verify")?;
        let inactive: bool = sqlx::query_scalar("SELECT NOT restore_ready AND mode='off' AND paused FROM memory_item_store_state WHERE binding_id=$1")
            .bind(ledger.binding).fetch_one(&pool).await.at("restore_final")?;
        if !inactive {
            bail!("restored serving barrier opened");
        }
        println!(
            "{}",
            serde_json::json!({"newer_fixture_ledger_reconciled":true,"local_families":families,"restore_inactive":true,"global_recovery_complete":false,"unqualified_families":["D11.recovery_exports","D12.external_references"],"production_ready":false})
        );
    }
    pool.close().await;
    Ok(())
}
