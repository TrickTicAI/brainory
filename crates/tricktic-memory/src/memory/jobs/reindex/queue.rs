//! Each source has one durable effect identity. Vector + progress commit together.
use super::*;
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Task {
    Backfill {
        reindex_id: Uuid,
        ordinal: i64,
        space_id: Uuid,
    },
    Shadow {
        shadow_id: Uuid,
    },
}
pub(super) async fn insert(
    tx: &mut Transaction<'static, Postgres>,
    reference: &Reference,
    payload: Value,
    key: Uuid,
    current: Option<Uuid>,
) -> Result<Uuid> {
    let max: i32 =
        sqlx::query_scalar("SELECT max_pending FROM memory_job_limits WHERE singleton FOR UPDATE")
            .fetch_one(&mut **tx)
            .await?;
    let pending:i64=sqlx::query_scalar("SELECT count(*) FROM memory_jobs WHERE state IN ('queued','running') AND payload IS NOT NULL AND ($1::uuid IS NULL OR id<>$1)").bind(current).fetch_one(&mut **tx).await?;
    if pending >= i64::from(max) {
        return Err(Error::Quota);
    }
    if reference.sources.is_empty() || reference.sources.len() > 100 {
        return Err(Error::Invalid);
    }
    let id = Uuid::new_v4();
    let secret: Uuid = sqlx::query_scalar(
        "SELECT idempotency_secret FROM memory_item_store_state WHERE binding_id=$1",
    )
    .bind(reference.scope.binding_id)
    .fetch_one(&mut **tx)
    .await?;
    let submission = memory_protocol::memory::jobs::Submission {
        version: 1,
        kind: KINDS[0].into(),
        reference: reference.clone(),
        idempotency_key: key,
        payload: payload.clone(),
    };
    let fingerprint = mac(secret, &serde_json::to_value(&submission)?)?;
    let id:Uuid=sqlx::query_scalar("INSERT INTO memory_jobs(id,binding_id,actor_id,kind,version,request_key,request_mac,reference,payload,lineages,incarnations,state) VALUES($1,$2,$3,'memory.reindex',1,$4,$5,$6,$7,$8,$9,'queued') ON CONFLICT(binding_id,actor_id,request_key) DO UPDATE SET id=memory_jobs.id RETURNING id")
        .bind(id).bind(reference.scope.binding_id).bind(reference.scope.actor_id).bind(key).bind(fingerprint).bind(serde_json::to_value(reference)?).bind(payload)
        .bind(reference.sources.iter().map(|s|s.lineage).collect::<Vec<_>>()).bind(reference.sources.iter().map(|s|s.incarnation).collect::<Vec<_>>()).fetch_one(&mut **tx).await?;
    Ok(id)
}
pub(super) async fn schedule(
    tx: &mut Transaction<'static, Postgres>,
    base: &Reference,
    run: Uuid,
    current: Option<Uuid>,
) -> Result<()> {
    let row=sqlx::query("SELECT space_id,state FROM memory_embedding_reindexes WHERE id=$1 AND binding_id=$2 AND actor_id=$3 FOR UPDATE")
        .bind(run).bind(base.scope.binding_id).bind(base.scope.actor_id).fetch_one(&mut **tx).await?;
    if row.try_get::<String, _>("state")? != "running" {
        return Ok(());
    }
    let outstanding: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM memory_embedding_work WHERE reindex_id=$1 AND state='queued')",
    )
    .bind(run)
    .fetch_one(&mut **tx)
    .await?;
    if outstanding {
        return Ok(());
    }
    let next:Option<(i64,Value)>=sqlx::query_as("SELECT ordinal,source FROM memory_embedding_work WHERE reindex_id=$1 AND state='pending' ORDER BY ordinal LIMIT 1 FOR UPDATE")
        .bind(run).fetch_optional(&mut **tx).await?;
    if let Some((ordinal, source)) = next {
        let source: source::Source = serde_json::from_value(source)?;
        let mut reference = base.clone();
        reference.sources = source.refs;
        let task = Task::Backfill {
            reindex_id: run,
            ordinal,
            space_id: row.try_get("space_id")?,
        };
        let secret: Uuid = sqlx::query_scalar(
            "SELECT idempotency_secret FROM memory_item_store_state WHERE binding_id=$1",
        )
        .bind(base.scope.binding_id)
        .fetch_one(&mut **tx)
        .await?;
        let key = mac(secret, &json!({"reindex":run,"ordinal":ordinal}))?[..32]
            .parse()
            .map_err(|_| Error::Invalid)?;
        let job = insert(tx, &reference, serde_json::to_value(task)?, key, current).await?;
        sqlx::query("UPDATE memory_embedding_work SET state='queued',job_id=$3 WHERE reindex_id=$1 AND ordinal=$2").bind(run).bind(ordinal).bind(job).execute(&mut **tx).await?;
    } else {
        sqlx::query("UPDATE memory_embedding_reindexes SET state='ready',reason=NULL,revision=revision+1 WHERE id=$1").bind(run).execute(&mut **tx).await?;
        sqlx::query("UPDATE memory_embedding_spaces SET state='ready' WHERE id=$1")
            .bind(row.try_get::<Uuid, _>("space_id")?)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}
