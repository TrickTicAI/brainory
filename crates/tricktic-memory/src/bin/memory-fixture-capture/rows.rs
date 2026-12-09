//! Row-level resume accounting; an allowed table is not a blanket exemption.
use super::*;
pub(super) type Census = BTreeMap<String, BTreeMap<String, Value>>;
fn key(table: &str, row: &Value) -> Result<String> {
    let fields: &[&str] = match table {
        "memory_item_store_state" => &["binding_id"],
        "memory_job_events" => &["event_id"],
        "memory_capture_requests" => &["binding_id", "actor_id", "authority_epoch", "request_key"],
        "memory_client_credentials" => &["client_id", "grant_id"],
        "memory_retrieval_cache" => &["binding_id", "cache_key"],
        _ => &["id"],
    };
    let values: Vec<_> = fields
        .iter()
        .map(|f| row.get(*f).cloned())
        .collect::<Option<_>>()
        .ok_or_else(|| anyhow::anyhow!("missing row key"))?;
    Ok(serde_json::to_string(&values)?)
}
pub(super) async fn capture(pool: &PgPool) -> Result<Census> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    let mut result = BTreeMap::new();
    for table in evidence::CHANGED_TABLES {
        let query = format!("SELECT to_jsonb(x) FROM {table} x LIMIT 1001");
        let rows: Vec<Value> = sqlx::query_scalar(&query).fetch_all(&mut *tx).await?;
        if rows.len() > 1000 {
            bail!("row evidence exceeds bound");
        }
        let mut keyed = BTreeMap::new();
        for row in rows {
            if keyed.insert(key(table, &row)?, row).is_some() {
                bail!("duplicate row key");
            }
        }
        result.insert(table.into(), keyed);
    }
    tx.commit().await?;
    Ok(result)
}
/// Seed may add its own fixture rows, but it cannot rewrite imported state into
/// a new baseline. Only the original binding's open/close epoch pair may change.
pub(super) fn seed_existing(before: &Census, after: &Census, binding: Uuid) -> Result<()> {
    let mut original_state = false;
    for table in evidence::CHANGED_TABLES {
        let previous = before
            .get(table)
            .ok_or_else(|| anyhow::anyhow!("missing pre-state"))?;
        let current = after
            .get(table)
            .ok_or_else(|| anyhow::anyhow!("missing post-state"))?;
        for (key, row) in previous {
            let saved = current
                .get(key)
                .ok_or_else(|| anyhow::anyhow!("existing seed row disappeared"))?;
            if table == "memory_item_store_state" && id(row, "binding_id", binding) {
                let mut expected = row.clone();
                let epoch = row["policy_epochs"]
                    .as_array()
                    .and_then(|v| v.first())
                    .and_then(Value::as_i64)
                    .and_then(|v| v.checked_add(2))
                    .ok_or_else(|| anyhow::anyhow!("invalid seed epoch"))?;
                expected["policy_epochs"][0] = json!(epoch);
                if *saved != expected {
                    bail!("unexpected original seed state mutation");
                }
                original_state = true;
            } else if row != saved {
                bail!("unexpected existing seed row mutation");
            }
        }
    }
    if !original_state {
        bail!("original seed state missing");
    }
    Ok(())
}
pub(super) fn same_except(a: &Value, b: &Value, allowed: &[&str]) -> bool {
    let mut a = a.clone();
    let mut b = b.clone();
    let (Some(a), Some(b)) = (a.as_object_mut(), b.as_object_mut()) else {
        return false;
    };
    for field in allowed {
        a.remove(*field);
        b.remove(*field);
    }
    a == b
}
fn id(row: &Value, field: &str, expected: Uuid) -> bool {
    row[field] == json!(expected)
}
fn increased(a: &Value, b: &Value, field: &str, delta: i64) -> bool {
    a[field]
        .as_i64()
        .zip(b[field].as_i64())
        .is_some_and(|(old, new)| old.checked_add(delta) == Some(new))
}
pub(super) fn existing_allowed(
    table: &str,
    a: &Value,
    b: &Value,
    old: &Receipt,
    new: &Receipt,
) -> bool {
    match table {
        "memory_capture_sources" if id(a, "id", old.source) => {
            same_except(
                a,
                b,
                &["actor_id", "cursor", "generation", "fence", "last_seen"],
            ) && id(b, "actor_id", new.agent_actor)
                && id(b, "generation", new.generation)
                && b["cursor"] == json!(new.cursor)
                && b["fence"].is_null()
        }
        "memory_clients" if id(a, "id", old.client) => {
            same_except(a, b, &["credential_id", "generation", "revision"])
                && id(b, "credential_id", new.agent_grant)
                && increased(a, b, "generation", 1)
                && increased(a, b, "revision", 1)
        }
        "memory_client_commands" if id(a, "id", old.command) => {
            same_except(a, b, &["state"]) && a["state"] == "pending" && b["state"] == "failed"
        }
        "memory_item_store_state"
            if id(a, "binding_id", old.original_binding)
                || id(a, "binding_id", old.capture_binding) =>
        {
            let mut epochs = a["policy_epochs"].clone();
            let Some(array) = epochs.as_array_mut() else {
                return false;
            };
            let Some(value) = array
                .first()
                .and_then(Value::as_i64)
                .and_then(|v| v.checked_add(2))
            else {
                return false;
            };
            array[0] = json!(value);
            same_except(a, b, &["policy_epochs", "snapshot_revision"])
                && b["policy_epochs"] == epochs
                && increased(
                    a,
                    b,
                    "snapshot_revision",
                    if id(a, "binding_id", old.capture_binding) {
                        2
                    } else {
                        0
                    },
                )
        }
        _ => false,
    }
}
pub(super) fn new_allowed(table: &str, row: &Value, new: &Receipt) -> bool {
    match table {
        "memory_facade_grants" => {
            let valid = new.owner_grants.iter().any(|v| id(row, "id", *v))
                || id(row, "id", new.agent_grant);
            valid
                && !row["revoked_at"].is_null()
                && row["revision"] == 2
                && (id(row, "binding_id", new.original_binding)
                    || id(row, "binding_id", new.capture_binding))
        }
        "memory_client_credentials" => {
            id(row, "client_id", new.client) && id(row, "grant_id", new.agent_grant)
        }
        "memory_client_commands" => {
            id(row, "id", new.command)
                && id(row, "client_id", new.client)
                && id(row, "binding_id", new.capture_binding)
                && row["action"] == "rotate"
                && row["state"] == "pending"
        }
        "memory_capture_admissions" => {
            (id(row, "id", new.admission) || id(row, "id", new.pending_admission))
                && id(row, "source_id", new.source)
                && id(row, "generation", new.generation)
                && row["revoked"] == true
        }
        "memory_capture_boundaries" => {
            id(row, "source_id", new.source)
                && id(row, "generation", new.generation)
                && ((row["end_offset"] == new.start
                    && row["reason"] == "uncertain"
                    && row["admission_id"].is_null())
                    || (row["start_offset"] == new.start
                        && row["end_offset"] == new.end
                        && id(row, "admission_id", new.admission)
                        && row["reason"] == "admitted")
                    || (row["start_offset"] == new.end
                        && row["end_offset"] == new.cursor
                        && id(row, "admission_id", new.pending_admission)
                        && row["reason"] == "admitted"))
        }
        "memory_capture_handoffs" => {
            id(row, "id", new.handoff)
                && id(row, "source_id", new.source)
                && id(row, "admission_id", new.admission)
                && row["start_offset"] == new.start
                && row["end_offset"] == new.end
                && row["phase"] == "checkpoint"
                && !row["payload"].is_null()
        }
        "memory_capture_requests" => {
            id(row, "receipt_id", new.handoff)
                && id(row, "actor_id", new.agent_actor)
                && id(row, "binding_id", new.capture_binding)
                && row["request_key"] == new.request_key
                && !row["request_mac"].is_null()
        }
        "memory_job_events" => {
            id(row, "job_id", new.job)
                && row["checkpoint"] == 0
                && row["delivered_at"].is_null()
                && ((row["revision"] == 1 && row["state"] == "queued" && row["reason"].is_null())
                    || (row["revision"] == 2
                        && row["state"] == "cancelled"
                        && row["reason"] == "policy"))
        }
        "memory_jobs" => {
            id(row, "id", new.job)
                && id(row, "binding_id", new.capture_binding)
                && id(row, "actor_id", new.agent_actor)
                && row["state"] == "cancelled"
                && row["reason"] == "policy"
                && row["attempts"] == 0
                && row["checkpoint"] == 0
                && row["dispatched"] == false
                && row["payload"].is_null()
                && row["reference"].is_null()
                && row["request_mac"].is_null()
        }
        "memory_retrieval_receipts" => {
            id(row, "id", new.recall)
                && id(row, "binding_id", new.original_binding)
                && row["selection"].as_array().is_some_and(|v| !v.is_empty())
        }
        _ => false,
    }
}
pub(super) fn resume_changes(
    before: &Census,
    after: &Census,
    old: &Receipt,
    new: &Receipt,
) -> Result<()> {
    if new.seed_generation != old.seed_generation
        || new.source != old.source
        || new.client != old.client
        || new.agent_grant == old.agent_grant
        || new.agent_actor == old.agent_actor
        || new.generation == old.generation
        || old.cursor.checked_add(20) != Some(new.start)
    {
        bail!("resume identities or boundary changed");
    }
    for table in evidence::CHANGED_TABLES {
        let a = before
            .get(table)
            .ok_or_else(|| anyhow::anyhow!("missing pre-state"))?;
        let b = after
            .get(table)
            .ok_or_else(|| anyhow::anyhow!("missing post-state"))?;
        for (key, row) in a {
            let current = b
                .get(key)
                .ok_or_else(|| anyhow::anyhow!("existing row disappeared"))?;
            if row != current && !existing_allowed(table, row, current, old, new) {
                bail!("unexpected existing row mutation");
            }
        }
        let added: Vec<_> = b
            .iter()
            .filter(|(key, _)| !a.contains_key(*key))
            .map(|(_, row)| row)
            .collect();
        let expected = match table {
            "memory_facade_grants" | "memory_capture_boundaries" => 3,
            "memory_capture_admissions" | "memory_job_events" => 2,
            "memory_client_credentials"
            | "memory_client_commands"
            | "memory_capture_handoffs"
            | "memory_capture_requests"
            | "memory_jobs"
            | "memory_retrieval_receipts" => 1,
            _ => 0,
        };
        if added.len() != expected || added.iter().any(|row| !new_allowed(table, row, new)) {
            bail!("unexpected new fixture rows");
        }
    }
    Ok(())
}
