//! Historical selection uses the same source, visibility, lineage and text
//! checks. A receipt commits in the same transaction as its versions.
use super::*;
use memory_protocol::memory::jobs::Purpose;

#[derive(Deserialize)]
struct Entry {
    handoff: Uuid,
    #[serde(default)]
    expected: Option<String>,
    #[serde(default)]
    turn_sha256: Option<String>,
    #[serde(flatten)]
    choice: Selection,
}

async fn reference(tx: &mut Tx, id: Uuid, historical: bool) -> jobs::Result<Reference> {
    lookup(tx, id, historical).await?.ok_or(jobs::Error::Denied)
}

/// None when the handoff is no longer eligible: revoked, erased, excluded or
/// past the 30-day apply window since the dry run.
async fn lookup(tx: &mut Tx, id: Uuid, historical: bool) -> jobs::Result<Option<Reference>> {
    let row=sqlx::query("SELECT a.scope,a.fence,s.lineage,s.incarnation,s.workspace_id,s.observation,st.fixture_only
        FROM memory_capture_handoffs h JOIN memory_capture_sources s ON s.id=h.source_id
        JOIN memory_capture_admissions a ON a.id=h.admission_id
        JOIN memory_item_store_state st ON st.binding_id=s.binding_id
        JOIN memory_facade_grants g ON g.binding_id=s.binding_id AND g.actor_id=s.actor_id AND g.credential_id=a.credential_id
        WHERE h.id=$1 AND s.binding_wide AND s.source_kind='transcript' AND h.phase<>'checkpoint'
        AND NOT a.revoked AND NOT s.erased AND NOT s.internal AND NOT s.excluded
        AND ($2 OR h.created_at>=now()-interval '30 days') FOR SHARE OF a,h,s")
        .bind(id).bind(historical).fetch_optional(&mut **tx).await?;
    let Some(row) = row else { return Ok(None) };
    let scope: Scope = serde_json::from_value(row.try_get("scope")?)?;
    let fence: Fence = serde_json::from_value(row.try_get("fence")?)?;
    validate_secondary_learning(tx, &scope, &fence, row.try_get("fixture_only")?).await?;
    let observation: domain::Observation = serde_json::from_value(row.try_get("observation")?)?;
    Ok(Some(Reference {
        scope,
        fence,
        egress_revision: 0,
        workspace_id: Some(row.try_get("workspace_id")?),
        observation_id: Some(observation.id),
        purpose: Purpose::Learning,
        sources: vec![SourceRef {
            family: "capture".into(),
            id: id.to_string(),
            revision: 1,
            lineage: row.try_get("lineage")?,
            incarnation: row.try_get("incarnation")?,
        }],
    }))
}

// Bind a decision to the complete handoff and the immutable version IDs
// it could affect in either scope. Include reversals, not just exact text.
// A revoked source or changed policy is independently checked by lookup.
async fn fingerprint(tx: &mut Tx, entry: &Entry) -> jobs::Result<Option<String>> {
    let row: Option<(Uuid, Uuid, String)> = sqlx::query_as(
        "SELECT b.account_id,b.id,h.payload#>>'{handoff,summary}'
         FROM memory_capture_handoffs h JOIN memory_capture_sources s ON s.id=h.source_id
         JOIN memory_facade_bindings b ON b.id=s.binding_id
         WHERE h.id=$1 AND NOT s.erased AND h.payload#>>'{handoff,summary}' IS NOT NULL",
    )
    .bind(entry.handoff)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((tenant, binding, summary)) = row else {
        return Ok(None);
    };
    let Some((words, _, _)) = locate(&summary, &entry.choice.prefix) else {
        return Ok(None);
    };
    if entry
        .turn_sha256
        .as_ref()
        .is_some_and(|digest| *digest != hex::encode(Sha256::digest(words.as_bytes())))
    {
        return Ok(None);
    }
    let versions:Vec<String>=sqlx::query_scalar(
        "SELECT v.id FROM memory_item_versions v JOIN memory_facade_bindings b ON b.id=v.binding_id
         WHERE v.tenant_id=$1 AND b.account_id=$1 AND (b.id=$2 OR b.scope_type='global_user')
         AND v.is_latest AND v.status='active' AND v.payload#>>'{metadata,source}'='owner_correction'
         AND (v.payload#>>'{metadata,owner_correction,identity}'=$3
           OR v.payload#>>'{metadata,owner_correction,directive}'=$4
           OR ($5 AND v.payload#>>'{metadata,owner_correction,subject}'=$6)) ORDER BY v.id")
        .bind(tenant).bind(binding).bind(hash(&normalized(words))).bind(directive(words))
        .bind(entry.choice.replaces).bind(hash(&normalized(&entry.choice.subject)))
        .fetch_all(&mut **tx).await?;
    Ok(Some(hash(
        &json!([binding, entry.handoff, summary, entry.choice, versions]).to_string(),
    )))
}

// Only the automatic path has all the votes and can check numbered
// pointers. Keep historical plan admission and fingerprints unchanged.
fn entries(input: Value) -> jobs::Result<Vec<Entry>> {
    let plan: Vec<Entry> = serde_json::from_value(input)?;
    if plan.iter().any(|entry| entry.choice.message.is_some()) {
        return Err(jobs::Error::Invalid);
    }
    Ok(plan)
}

async fn prepare(tx: &mut Tx, plan: Value) -> jobs::Result<Value> {
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut **tx)
        .await?;
    let entries = entries(plan)?;
    let mut pins = Vec::with_capacity(entries.len());
    for entry in entries {
        pins.push(fingerprint(tx, &entry).await?.unwrap_or_default());
    }
    Ok(json!(pins))
}

async fn admitted(
    tx: &mut Tx,
    entry: &Entry,
    historical: bool,
    options: &Options,
) -> jobs::Result<Option<(Reference, source::Snapshot)>> {
    let Some(r) = lookup(tx, entry.handoff, historical).await? else {
        return Ok(None);
    };
    let source = source::load(tx, &r, options, false).await?;
    Ok(Some((r, source)))
}

async fn apply(tx: &mut Tx, id: Uuid, input: Value, historical: bool) -> jobs::Result<Value> {
    let entries = entries(input)?;
    let done: Option<bool> = sqlx::query_scalar(
        "SELECT reverted_at IS NULL FROM memory_owner_correction_runs WHERE id=$1",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    match done {
        Some(true) => {
            return Ok(
                json!({"receipt":id,"changes":[],"already_applied":true,"global":0,"retired":0,"skipped":0}),
            )
        }
        Some(false) => return Err(jobs::Error::Conflict),
        None => {}
    }
    // Compare all entries before our own first write. A later turn in this
    // plan can legitimately supersede an earlier one in the same lineage.
    let mut ready = Vec::new();
    let mut changes = Vec::new();
    // A reviewed handoff that has aged out or been withdrawn since the dry
    // run is skipped and counted; it never aborts the other entries.
    let mut skipped = 0;
    let options = Options {
        binding_applicability: true,
        ..Options::default()
    };
    for entry in entries {
        let (r, source) = match admitted(tx, &entry, historical, &options).await {
            Ok(Some(pair)) => pair,
            Ok(None) | Err(jobs::Error::Denied | jobs::Error::Conflict | jobs::Error::NotFound) => {
                skipped += 1;
                continue;
            }
            Err(e) => return Err(e),
        };
        if let Some(expected) = &entry.expected {
            if fingerprint(tx, &entry).await?.as_ref() != Some(expected) {
                skipped += 1;
                continue;
            }
        } else if !historical {
            // Old unpinned plans are only for test fixtures and replays.
            let fixture:bool=sqlx::query_scalar("SELECT fixture_only OR (current_database()='memory_test'
              AND coalesce(current_setting('tricktic.scratch_container',true) LIKE 'tricktic-mem-test-%',false))
              FROM memory_item_store_state WHERE binding_id=$1").bind(r.scope.binding_id).fetch_one(&mut **tx).await?;
            if !fixture {
                return Err(jobs::Error::Invalid);
            }
        }
        ready.push((entry, r, source));
    }
    for (entry, r, source) in ready {
        let payload: Value = serde_json::from_str(&source.evidence[0].content)?;
        let summary = payload["summary"].as_str().ok_or(jobs::Error::Invalid)?;
        let Some((words, prev, turn)) = locate(summary, &entry.choice.prefix) else {
            skipped += 1;
            continue;
        };
        changes.extend(publish(tx, &r, &entry.choice, words, prev, turn, Some(id)).await?);
    }
    sqlx::query("INSERT INTO memory_owner_correction_runs(id,changes) VALUES($1,$2)")
        .bind(id)
        .bind(json!(changes))
        .execute(&mut **tx)
        .await?;
    // Counts only: how many versions went to global memory, and how many
    // project copies they retired.
    let retired = changes.iter().filter(|c| c["retired"] == true).count();
    let global = changes
        .iter()
        .filter(|c| c["retired"] != true && c["global"] == true)
        .count();
    Ok(json!({"receipt":id,"changes":changes,"skipped":skipped,"global":global,"retired":retired}))
}

async fn undo(tx: &mut Tx, id: Uuid) -> jobs::Result<Value> {
    let receipt:Value=sqlx::query_scalar("UPDATE memory_owner_correction_runs SET reverted_at=clock_timestamp() WHERE id=$1 AND reverted_at IS NULL RETURNING changes")
        .bind(id).fetch_optional(&mut **tx).await?.ok_or(jobs::Error::Conflict)?;
    let changes = receipt.as_array().ok_or(jobs::Error::Invalid)?;
    let mut seen = HashSet::new();
    for last in changes.iter().rev() {
        let lineage: Uuid = serde_json::from_value(last["lineage"].clone())?;
        if !seen.insert(lineage) {
            continue;
        }
        let first = changes
            .iter()
            .find(|v| v["lineage"] == last["lineage"])
            .ok_or(jobs::Error::Invalid)?;
        let source = reference(tx, serde_json::from_value(last["handoff"].clone())?, true).await?;
        let r = if json!(source.scope.binding_id) == last["binding"] {
            source
        } else {
            global(tx, &source).await?.ok_or(jobs::Error::Denied)?
        };
        if last["binding"] != json!(r.scope.binding_id) {
            return Err(jobs::Error::Denied);
        }
        // A retired project copy is undone from its archived version.
        let retired = last["retired"] == true;
        let current:Value=sqlx::query_scalar("SELECT payload FROM memory_item_versions WHERE binding_id=$1 AND lineage_id=$2 AND is_latest AND status=$3 AND payload IS NOT NULL FOR UPDATE")
            .bind(r.scope.binding_id).bind(lineage).bind(if retired {"archived"} else {"active"}).fetch_optional(&mut **tx).await?.ok_or(jobs::Error::Conflict)?;
        let before: Record = serde_json::from_value(current)?;
        let ours = if retired {
            &before.metadata["automatic_decision"]["archived"]["run"]
        } else {
            &before.metadata["owner_correction"]["run"]
        };
        if *ours != json!(id) || last["id"] != before.id || before.requires_owner() {
            return Err(jobs::Error::Conflict);
        }
        if let Some(old) = first["previous"].as_str() {
            let original:Value=sqlx::query_scalar("SELECT payload FROM memory_item_versions WHERE binding_id=$1 AND lineage_id=$2 AND id=$3 AND payload IS NOT NULL")
                .bind(r.scope.binding_id).bind(lineage).bind(old).fetch_one(&mut **tx).await?;
            let mut restored: Record = serde_json::from_value(original)?;
            let sources = write::sources_of(tx, &r, old).await?;
            if sources.is_empty()
                || sources.iter().any(|s| {
                    s.metadata["revoked"] == true
                        || s.extensions.get("revoked") == Some(&Value::Bool(true))
                        || s.extensions.contains_key("deleted_at")
                })
            {
                return Err(jobs::Error::Denied);
            }
            restored.id = format!("mem_{}", Uuid::new_v4());
            restored.revision = before.revision + 1;
            restored.predecessor_id = Some(before.id.clone());
            restored.recorded_from = formatted(write::now_after(Some(&before))?);
            restored.created_at = restored.recorded_from.clone();
            write::succeed(tx, &r, &before, &restored, &sources).await?;
        } else if !retired {
            write::archive(tx, &r, &before, None).await?;
        }
        sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1")
            .bind(r.scope.binding_id).execute(&mut **tx).await?;
    }
    Ok(json!({"reverted":id,"lineages":seen.len()}))
}

/// Operator entry point. Extended replay is only for attested scratch Postgres.
pub async fn run(pool: &PgPool, mode: &str, id: Uuid, input: Value) -> jobs::Result<Value> {
    let mut tx = pool.begin().await?;
    let result = match mode {
        "prepare" => prepare(&mut tx, input).await?,
        "apply" => {
            sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
                .execute(&mut *tx)
                .await?;
            apply(&mut tx, id, input, false).await?
        }
        "replay" => {
            let scratch:bool=sqlx::query_scalar("SELECT coalesce(current_setting('tricktic.scratch_container',true) LIKE 'tricktic-mem-test-%',false) AND current_database()='memory_test'")
                .fetch_one(&mut *tx).await?;
            if !scratch {
                return Err(jobs::Error::Denied);
            }
            apply(&mut tx, id, input, true).await?
        }
        "undo" => undo(&mut tx, id).await?,
        _ => return Err(jobs::Error::Invalid),
    };
    tx.commit().await?;
    Ok(result)
}
