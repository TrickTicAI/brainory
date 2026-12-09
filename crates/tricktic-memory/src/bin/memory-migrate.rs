//! Bounded inactive native import. Production activation is a separate operation.
use anyhow::{anyhow, bail, Result};
use memory_protocol::memory::{Fence, Scope};
use serde::Deserialize;
use std::{
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};
use tricktic_memory::{
    db,
    memory::store::items::{
        metrix::{candidates, feedback, graph, quality, references, standalone, Manifest},
        AuthoritySelection, ItemStore,
    },
};
#[path = "memory-migrate/operator.rs"]
mod operator;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Principal {
    scope: Scope,
    fence: Fence,
}

fn private_bytes(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(|_| anyhow!("private migration file unavailable"))?;
    let metadata = file
        .metadata()
        .map_err(|_| anyhow!("migration file metadata unavailable"))?;
    if !metadata.is_file()
        // SAFETY: geteuid has no preconditions.
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.nlink() != 1
        || metadata.permissions().mode() & 0o077 != 0
        || metadata.len() > limit as u64
    {
        bail!("private bounded regular migration file required");
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| anyhow!("migration file read failed"))?;
    if bytes.len() > limit {
        bail!("migration file exceeds bound");
    }
    Ok(bytes)
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<()> {
    // SQL errors can contain source rows. Keep private data and file paths out
    // of stderr; operators retain input/receipt artifacts under private custody.
    // Store errors are fixed, data-free categories; anything else is reported
    // only as an input/configuration failure.
    run().await.map_err(|e| {
        let category = e
            .downcast_ref::<tricktic_memory::memory::store::items::Error>()
            .map(ToString::to_string)
            .unwrap_or_else(|| "input or configuration".into());
        anyhow!("inactive migration failed ({category}); target remains unavailable")
    })
}
async fn run() -> Result<()> {
    let mode = std::env::var("TRICKTIC_MEMORY_MODE").unwrap_or_default();
    if !matches!(mode.as_str(), "owned-fixture" | "closed-import" | "serving") {
        bail!("explicit owned-fixture, closed-import or serving import mode required");
    }
    let args: Vec<_> = std::env::args_os().collect();
    if !(3..=4).contains(&args.len()) {
        bail!("usage: memory-migrate PLAN_DIRECTORY PRINCIPAL_FILE [GROUP_LIMIT]");
    }
    let root = Path::new(&args[1]);
    let metadata =
        std::fs::symlink_metadata(root).map_err(|_| anyhow!("migration directory unavailable"))?;
    if !metadata.is_dir()
        || metadata.permissions().mode() & 0o077 != 0
        // SAFETY: geteuid has no preconditions.
        || metadata.uid() != unsafe { libc::geteuid() }
    {
        bail!("private migration directory required");
    }
    let plan: serde_json::Value = serde_json::from_slice(&private_bytes(
        &root.join("manifest.json"),
        16 * 1024 * 1024,
    )?)
    .map_err(|_| anyhow!("invalid native migration manifest"))?;
    let principal: Principal =
        serde_json::from_slice(&private_bytes(Path::new(&args[2]), 256 * 1024)?)
            .map_err(|_| anyhow!("invalid independently provisioned principal"))?;
    let limit = if args.len() == 4 {
        args[3]
            .to_str()
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|v| *v > 0)
            .ok_or_else(|| anyhow!("invalid group limit"))?
    } else {
        usize::MAX
    };
    let url = std::env::var("TRICKTIC_MEMORY_DATABASE_URL")
        .map_err(|_| anyhow!("dedicated migration database configuration missing"))?;
    let pool = db::connect_url(&url).await?;
    let store = if mode == "owned-fixture" {
        ItemStore::new(pool.clone(), AuthoritySelection::OwnedFixture)
    } else if mode == "serving" {
        // Real bindings prepared with `memory-service prepare-import`: off,
        // paused and restore-ready, so nothing serves while the import runs.
        ItemStore::new(pool.clone(), AuthoritySelection::Serving)
    } else {
        operator::load(pool.clone())?
    };
    if plan["contract_version"] == standalone::VERSION {
        let plan: standalone::Manifest = serde_json::from_value(plan)
            .map_err(|_| anyhow!("invalid legacy standalone history manifest"))?;
        store
            .begin_metrix_standalone_history(&principal.scope, &principal.fence, &plan)
            .await?;
        for receipt in plan.rows.iter().take(limit) {
            let bytes = private_bytes(
                &root.join(format!("{}.json", receipt.native_id)),
                16 * 1024 * 1024,
            )?;
            let raw = std::str::from_utf8(&bytes)
                .map_err(|_| anyhow!("invalid legacy standalone history encoding"))?;
            store
                .import_metrix_standalone_history_row(
                    &principal.scope,
                    &principal.fence,
                    &plan,
                    raw,
                )
                .await?;
        }
        let complete = limit >= plan.rows.len();
        if complete {
            store
                .finish_metrix_standalone_history(&principal.scope, &principal.fence, &plan)
                .await?;
        }
        println!(
            "{}",
            serde_json::json!({"imported_groups":limit.min(plan.rows.len()),"standalone_history_complete":complete,"execution_authorized":false,"production_ready":false})
        );
        pool.close().await;
        return Ok(());
    }
    if plan["contract_version"] == references::VERSION {
        let plan: references::Manifest = serde_json::from_value(plan)
            .map_err(|_| anyhow!("invalid legacy reference history manifest"))?;
        store
            .begin_metrix_reference_history(&principal.scope, &principal.fence, &plan)
            .await?;
        // Bounded batches keep every per-row check but admit the plan once.
        let receipts: Vec<_> = plan.rows.iter().take(limit).collect();
        for chunk in receipts.chunks(500) {
            let mut raws = Vec::with_capacity(chunk.len());
            for receipt in chunk {
                let bytes = private_bytes(
                    &root.join(format!("{}.json", receipt.native_id)),
                    16 * 1024 * 1024,
                )?;
                raws.push(
                    String::from_utf8(bytes)
                        .map_err(|_| anyhow!("invalid legacy reference history encoding"))?,
                );
            }
            let raws: Vec<&str> = raws.iter().map(String::as_str).collect();
            store
                .import_metrix_reference_history_rows(
                    &principal.scope,
                    &principal.fence,
                    &plan,
                    &raws,
                )
                .await?;
        }
        let complete = limit >= plan.rows.len();
        if complete {
            store
                .finish_metrix_reference_history(&principal.scope, &principal.fence, &plan)
                .await?;
        }
        println!(
            "{}",
            serde_json::json!({"imported_groups":limit.min(plan.rows.len()),"reference_history_complete":complete,"serving_authorized":false,"production_ready":false})
        );
        pool.close().await;
        return Ok(());
    }
    if plan["contract_version"] == quality::VERSION {
        let plan: quality::Manifest = serde_json::from_value(plan)
            .map_err(|_| anyhow!("invalid legacy quality history manifest"))?;
        store
            .begin_metrix_quality_history(&principal.scope, &principal.fence, &plan)
            .await?;
        for receipt in plan.rows.iter().take(limit) {
            let bytes = private_bytes(
                &root.join(format!("{}.json", receipt.native_id)),
                16 * 1024 * 1024,
            )?;
            let raw = std::str::from_utf8(&bytes)
                .map_err(|_| anyhow!("invalid legacy quality history encoding"))?;
            store
                .import_metrix_quality_history_row(&principal.scope, &principal.fence, &plan, raw)
                .await?;
        }
        let complete = limit >= plan.rows.len();
        if complete {
            store
                .finish_metrix_quality_history(&principal.scope, &principal.fence, &plan)
                .await?;
        }
        println!(
            "{}",
            serde_json::json!({"imported_groups":limit.min(plan.rows.len()),"quality_history_complete":complete,"learning_eligible":false,"production_ready":false})
        );
        pool.close().await;
        return Ok(());
    }
    if plan["contract_version"] == feedback::VERSION {
        let plan: feedback::Manifest = serde_json::from_value(plan)
            .map_err(|_| anyhow!("invalid legacy feedback manifest"))?;
        store
            .begin_metrix_feedback(&principal.scope, &principal.fence, &plan)
            .await?;
        // Bounded batches keep every per-row check but admit the plan once.
        let receipts: Vec<_> = plan.rows.iter().take(limit).collect();
        for chunk in receipts.chunks(500) {
            let mut raws = Vec::with_capacity(chunk.len());
            for receipt in chunk {
                let bytes = private_bytes(
                    &root.join(format!("{}.json", receipt.native_id)),
                    16 * 1024 * 1024,
                )?;
                raws.push(
                    String::from_utf8(bytes)
                        .map_err(|_| anyhow!("invalid legacy feedback encoding"))?,
                );
            }
            let raws: Vec<&str> = raws.iter().map(String::as_str).collect();
            store
                .import_metrix_feedback_rows(&principal.scope, &principal.fence, &plan, &raws)
                .await?;
        }
        let complete = limit >= plan.rows.len();
        if complete {
            store
                .finish_metrix_feedback(&principal.scope, &principal.fence, &plan)
                .await?;
        }
        println!(
            "{}",
            serde_json::json!({"imported_groups":limit.min(plan.rows.len()),"feedback_history_complete":complete,"learning_eligible":false,"production_ready":false})
        );
        pool.close().await;
        return Ok(());
    }
    if plan["contract_version"] == graph::VERSION {
        let plan: graph::Manifest = serde_json::from_value(plan)
            .map_err(|_| anyhow!("invalid native graph history manifest"))?;
        store
            .begin_metrix_graph(&principal.scope, &principal.fence, &plan)
            .await?;
        for receipt in plan.rows.iter().take(limit) {
            let bytes = private_bytes(
                &root.join(format!("{}.json", receipt.native_id)),
                16 * 1024 * 1024,
            )?;
            let raw = std::str::from_utf8(&bytes)
                .map_err(|_| anyhow!("invalid graph history encoding"))?;
            store
                .import_metrix_graph_row(&principal.scope, &principal.fence, &plan, raw)
                .await?;
        }
        let complete = limit >= plan.rows.len();
        if complete {
            store
                .finish_metrix_graph(&principal.scope, &principal.fence, &plan)
                .await?;
        }
        let mut serving = graph::ServingResult::default();
        if complete {
            for row in &plan.rows {
                let result = store
                    .materialize_metrix_graph_row(
                        &principal.scope,
                        &principal.fence,
                        &plan,
                        row.native_id,
                    )
                    .await?;
                serving.entities += result.entities;
                serving.relations += result.relations;
                serving.history_only += result.history_only;
            }
        }
        println!(
            "{}",
            serde_json::json!({"imported_groups":limit.min(plan.rows.len()),"graph_history_projection_complete":complete,"serving_graph_projection_complete":complete,"serving":serving,"production_ready":false})
        );
        pool.close().await;
        return Ok(());
    }
    if plan["contract_version"] == candidates::VERSION {
        let plan: candidates::Manifest = serde_json::from_value(plan)
            .map_err(|_| anyhow!("invalid native candidate manifest"))?;
        store
            .begin_metrix_candidates(&principal.scope, &principal.fence, &plan)
            .await?;
        for receipt in plan.groups.iter().take(limit) {
            let bytes = private_bytes(
                &root.join(format!("{}.json", receipt.lineage_id)),
                16 * 1024 * 1024,
            )?;
            let raw = std::str::from_utf8(&bytes).map_err(|_| anyhow!("invalid group encoding"))?;
            store
                .import_metrix_candidate(&principal.scope, &principal.fence, &plan, raw)
                .await?;
        }
        let complete = limit >= plan.groups.len();
        if complete {
            store
                .finish_metrix_candidates(&principal.scope, &principal.fence, &plan)
                .await?;
        }
        println!(
            "{}",
            serde_json::json!({"imported_groups":limit.min(plan.groups.len()),"candidate_projection_complete":complete,"production_ready":false})
        );
        pool.close().await;
        return Ok(());
    }
    let plan: Manifest =
        serde_json::from_value(plan).map_err(|_| anyhow!("invalid native item manifest"))?;
    store
        .begin_metrix_import(&principal.scope, &principal.fence, &plan)
        .await?;
    for receipt in plan.groups.iter().take(limit) {
        let bytes = private_bytes(
            &root.join(format!("{}.json", receipt.lineage_id)),
            16 * 1024 * 1024,
        )?;
        let raw = std::str::from_utf8(&bytes).map_err(|_| anyhow!("invalid group encoding"))?;
        store
            .import_metrix_group(&principal.scope, &principal.fence, &plan, raw)
            .await?;
    }
    let complete = limit >= plan.groups.len();
    if complete {
        store
            .finish_metrix_import(&principal.scope, &principal.fence, &plan)
            .await?;
    }
    println!(
        "{}",
        serde_json::json!({"imported_groups":limit.min(plan.groups.len()),"item_projection_complete":complete,"production_ready":false})
    );
    pool.close().await;
    Ok(())
}
