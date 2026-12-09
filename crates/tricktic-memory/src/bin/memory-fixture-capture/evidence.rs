use super::*;
pub(super) const CHANGED_TABLES: [&str; 14] = [
    "memory_capture_admissions",
    "memory_capture_boundaries",
    "memory_capture_handoffs",
    "memory_capture_requests",
    "memory_capture_sources",
    "memory_client_commands",
    "memory_client_credentials",
    "memory_clients",
    "memory_facade_grants",
    "memory_item_store_state",
    "memory_job_events",
    "memory_jobs",
    "memory_retrieval_cache",
    "memory_retrieval_receipts",
];
pub(super) async fn fingerprints(pool: &PgPool, r: &Receipt) -> Result<BTreeMap<String, String>> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    let mut result = BTreeMap::new();
    // Complete relevant rows, not only selected counters: payloads and request
    // MACs enter only private SHA256s, never the receipt or process output.
    for table in CHANGED_TABLES {
        let predicate = match table {
            "memory_capture_admissions"
            | "memory_capture_boundaries"
            | "memory_capture_handoffs" => "source_id=$1",
            "memory_capture_sources" => "id=$1",
            "memory_client_credentials" => "client_id=$1",
            "memory_job_events" => "job_id=$1",
            _ => "binding_id=ANY($1)",
        };
        let query=format!("SELECT to_jsonb(x) AS value FROM {table} x WHERE {predicate} ORDER BY to_jsonb(x)::text LIMIT 1001");
        let rows: Vec<Value> = match table {
            "memory_capture_admissions"
            | "memory_capture_boundaries"
            | "memory_capture_handoffs"
            | "memory_capture_sources" => {
                sqlx::query_scalar(&query)
                    .bind(r.source)
                    .fetch_all(&mut *tx)
                    .await?
            }
            "memory_job_events" => {
                sqlx::query_scalar(&query)
                    .bind(r.job)
                    .fetch_all(&mut *tx)
                    .await?
            }
            "memory_client_credentials" => {
                sqlx::query_scalar(&query)
                    .bind(r.client)
                    .fetch_all(&mut *tx)
                    .await?
            }
            _ => {
                sqlx::query_scalar(&query)
                    .bind([r.original_binding, r.capture_binding].as_slice())
                    .fetch_all(&mut *tx)
                    .await?
            }
        };
        if rows.len() > 1000 {
            bail!("fixture evidence exceeds bound");
        }
        result.insert(table.into(), guard::hash(&serde_json::to_vec(&rows)?));
    }
    // Original imported history must survive every diagnostic phase unchanged.
    for (label,query) in [
        ("original_versions","SELECT to_jsonb(v) FROM memory_item_versions v WHERE binding_id=$1 ORDER BY id LIMIT 1001"),
        ("original_sources","SELECT to_jsonb(s) FROM memory_item_sources s JOIN memory_item_versions v ON v.tenant_id=s.tenant_id AND v.id=s.item_id WHERE v.binding_id=$1 ORDER BY s.item_id,s.id LIMIT 1001"),
    ] {
        let rows:Vec<Value>=sqlx::query_scalar(query).bind(r.original_binding).fetch_all(&mut *tx).await?;
        if rows.is_empty()||rows.len()>1000{bail!("fixture original history bound differs");}
        result.insert(label.into(),guard::hash(&serde_json::to_vec(&rows)?));
    }
    tx.commit().await?;
    Ok(result)
}
pub(super) fn identity(p: &Principal, r: &Receipt) -> Result<()> {
    if r.contract != CONTRACT
        || r.seed_generation.is_nil()
        || r.tenant != p.scope.tenant_id
        || r.original_binding != p.scope.binding_id
        || r.authority != p.scope.authority_id
        || r.installation != p.scope.installation_id
        || r.authority_epoch != p.scope.authority_epoch
        || r.capture_binding == r.original_binding
        || r.capture_binding.is_nil()
        || r.source.is_nil()
        || r.client.is_nil()
        || r.start < 0
        || r.end.checked_sub(r.start) != Some(20)
        || r.end.checked_add(20) != Some(r.cursor)
        || r.owner_grants.len() != 2
        || r.changed_tables
            != CHANGED_TABLES
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
    {
        bail!("fixture receipt identity differs");
    }
    Ok(())
}
pub(super) async fn verify(pool: &PgPool, p: &Principal, r: &Receipt) -> Result<()> {
    identity(p, r)?;
    guard::closed(pool).await?;
    if fingerprints(pool, r).await? != r.state_fingerprints {
        bail!("fixture state fingerprints differ");
    }
    assertions(pool, r).await
}
pub(super) async fn assertions(pool: &PgPool, r: &Receipt) -> Result<()> {
    let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_capture_sources s JOIN memory_clients c ON c.id=$2 WHERE s.id=$1 AND s.binding_id=$3 AND s.actor_id=$4 AND s.cursor=$5 AND s.generation=$6 AND s.fence IS NULL AND NOT s.erased AND c.binding_id=s.binding_id AND c.credential_id=$7 AND c.host_id=$8 AND c.daemon_id=$9) AND EXISTS(SELECT 1 FROM memory_capture_handoffs WHERE id=$10 AND source_id=$1 AND admission_id=$11 AND start_offset=$12 AND end_offset=$13 AND phase='checkpoint' AND payload IS NOT NULL AND request_mac IS NOT NULL) AND EXISTS(SELECT 1 FROM memory_capture_requests WHERE binding_id=$3 AND receipt_id=$10 AND request_key=$14 AND request_mac IS NOT NULL) AND EXISTS(SELECT 1 FROM memory_capture_admissions WHERE id=$15 AND source_id=$1 AND revoked)")
        .bind(r.source).bind(r.client).bind(r.capture_binding).bind(r.agent_actor).bind(r.cursor).bind(r.generation).bind(r.agent_grant).bind(r.host).bind(r.daemon).bind(r.handoff).bind(r.admission).bind(r.start).bind(r.end).bind(&r.request_key).bind(r.pending_admission).fetch_one(pool).await?;
    let job:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_jobs WHERE id=$1 AND binding_id=$2 AND actor_id=$3 AND state='cancelled' AND reason='policy' AND attempts=0 AND checkpoint=0 AND NOT dispatched AND payload IS NULL AND reference IS NULL AND request_mac IS NULL)")
        .bind(r.job).bind(r.capture_binding).bind(r.agent_actor).fetch_one(pool).await?;
    let recalled:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_retrieval_receipts WHERE id=$1 AND binding_id=$2 AND jsonb_array_length(selection)>0)")
        .bind(r.recall).bind(r.original_binding).fetch_one(pool).await?;
    if !valid || !job || !recalled {
        bail!("fixture receipt effects missing");
    }
    Ok(())
}
/// Immutable acknowledged capture and terminal job rows are retained across
/// resume. New boundaries/grants may change, old evidence is never rewritten.
pub(super) async fn retained(pool: &PgPool, r: &Receipt) -> Result<String> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION READ ONLY")
        .execute(&mut *tx)
        .await?;
    let mut rows = Vec::new();
    for (query, id) in [
        (
            "SELECT to_jsonb(h) FROM memory_capture_handoffs h WHERE id=$1",
            r.handoff,
        ),
        ("SELECT to_jsonb(j) FROM memory_jobs j WHERE id=$1", r.job),
        (
            "SELECT to_jsonb(q) FROM memory_capture_requests q WHERE receipt_id=$1",
            r.handoff,
        ),
    ] {
        let row: Value = sqlx::query_scalar(query)
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        rows.push(row);
    }
    tx.commit().await?;
    Ok(guard::hash(&serde_json::to_vec(&rows)?))
}
