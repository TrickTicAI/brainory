//! Synthetic disposable capture/current-state recovery drill. Never deployment.
use anyhow::{bail, Result};
use memory_protocol::{
    memory::{Fence, Scope},
    Uuid,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{PgPool, Row};
use std::{collections::BTreeMap, path::Path};
use tricktic_memory::memory::store::items::{AuthoritySelection, ItemStore};
#[path = "memory-fixture-capture/evidence.rs"]
mod evidence;
#[path = "memory-fixture-capture/flow.rs"]
mod flow;
#[path = "memory-fixture-capture/guard.rs"]
mod guard;
#[path = "memory-fixture-capture/principal.rs"]
mod principal;
#[path = "memory-fixture-capture/jobs.rs"]
mod queue;
#[path = "memory-fixture-capture/rows.rs"]
mod rows;
#[cfg(test)]
#[path = "memory-fixture-capture/tests.rs"]
mod tests;
const CONTRACT: &str = "tricktic.memory.fixture-capture-recovery.v1";
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Principal {
    scope: Scope,
    fence: Fence,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    contract: String,
    seed_generation: Uuid,
    tenant: Uuid,
    original_binding: Uuid,
    capture_binding: Uuid,
    repository: Uuid,
    installation: Uuid,
    authority: Uuid,
    authority_epoch: i64,
    host: Uuid,
    daemon: Uuid,
    client: Uuid,
    source: Uuid,
    session: Uuid,
    workspace: Uuid,
    observation: Uuid,
    incarnation: Uuid,
    lineage: Uuid,
    generation: Uuid,
    agent_grant: Uuid,
    agent_actor: Uuid,
    owner_grants: Vec<Uuid>,
    command: Uuid,
    handoff: Uuid,
    admission: Uuid,
    pending_admission: Uuid,
    job: Uuid,
    recall: Uuid,
    start: i64,
    end: i64,
    cursor: i64,
    request_key: String,
    parent_receipt_sha256: Option<String>,
    state_fingerprints: BTreeMap<String, String>,
    changed_tables: Vec<String>,
}
#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> std::process::ExitCode {
    match tokio::time::timeout(std::time::Duration::from_secs(90), run()).await {
        Ok(Ok(summary)) => {
            println!("{summary}");
            std::process::ExitCode::SUCCESS
        }
        // Static category only; errors can carry SQL values, paths or credentials.
        _ => {
            eprintln!("Error: fixture_capture:failed");
            std::process::ExitCode::FAILURE
        }
    }
}
async fn run() -> Result<Value> {
    let args: Vec<_> = std::env::args_os().collect();
    let phase = args.get(1).and_then(|s| s.to_str()).unwrap_or("");
    if !matches!(
        (phase, args.len()),
        ("seed", 4) | ("verify", 5) | ("resume", 6)
    ) {
        bail!("invalid fixture operation");
    }
    let principal: Principal = serde_json::from_slice(&guard::private(Path::new(&args[2]))?)?;
    let pool = guard::connect(&principal).await?;
    let path = Path::new(&args[3]);
    match phase {
        "seed" => {
            if path.exists() {
                bail!("fixture seed receipt already exists");
            }
            let receipt = flow::seed(&pool, &principal).await?;
            guard::write(path, &serde_json::to_vec(&receipt)?)?;
            Ok(
                json!({"capture_recovery_contract":CONTRACT,"phase":"seed","accepted_handoffs":1,"job_state":"cancelled","job_completed":false,"recall_verified":true,"restore_inactive":true,"production_ready":false}),
            )
        }
        "verify" | "resume" => {
            let bytes = guard::private(path)?;
            let expected = args[4]
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("invalid fixture digest"))?;
            guard::digest(&bytes, expected)?;
            let receipt: Receipt = serde_json::from_slice(&bytes)?;
            evidence::verify(&pool, &principal, &receipt).await?;
            if phase == "verify" {
                return Ok(
                    json!({"capture_recovery_contract":CONTRACT,"phase":"verify","state_fingerprints_match":true,"restore_inactive":true,"production_ready":false}),
                );
            }
            let output = Path::new(&args[5]);
            if output.exists() {
                bail!("fixture resume receipt already exists");
            }
            let result = flow::resume(&pool, &principal, receipt, expected).await?;
            guard::write(output, &serde_json::to_vec(&result)?)?;
            Ok(
                json!({"capture_recovery_contract":CONTRACT,"phase":"resume","old_grant_rejected":true,"old_span_rejected":true,"new_capture_verified":true,"recall_verified":true,"job_state":"cancelled","job_completed":false,"restore_inactive":true,"production_ready":false}),
            )
        }
        _ => unreachable!(),
    }
}
