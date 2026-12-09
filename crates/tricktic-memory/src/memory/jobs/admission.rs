use super::*;
use hmac::{Hmac, Mac};
use sha2::Sha256;
impl Worker {
    pub async fn submit(&self, s: Submission) -> Result<Receipt> {
        if s.reference.sources.len() > 100
            || serde_json::to_vec(&s)?.len() > 60 * 1024
            || s.reference
                .sources
                .iter()
                .any(|r| r.id.len() > 256 || r.revision < 1)
        {
            return Err(Error::Invalid);
        }
        let mut a = self.gate(&s).await?;
        let mut mac =
            Hmac::<Sha256>::new_from_slice(a.secret.as_bytes()).map_err(|_| Error::Invalid)?;
        mac.update(&serde_json::to_vec(&s)?);
        let mac = hex::encode(mac.finalize().into_bytes());
        // Lock order: policy rows -> queue limits -> job. The global memory-only
        // admission row serializes count+insert across processes, not terminals.
        let max: i32 = sqlx::query_scalar(
            "SELECT max_pending FROM memory_job_limits WHERE singleton FOR UPDATE",
        )
        .fetch_one(&mut *a.tx)
        .await?;
        let previous:Option<(Uuid,Option<String>)>=sqlx::query_as("SELECT id,request_mac FROM memory_jobs WHERE binding_id=$1 AND actor_id=$2 AND request_key=$3")
            .bind(s.reference.scope.binding_id).bind(s.reference.scope.actor_id).bind(s.idempotency_key).fetch_optional(&mut *a.tx).await?;
        if let Some((id, saved)) = previous {
            if saved.as_deref() != Some(&mac) {
                return Err(Error::Conflict);
            }
            let receipt = receipt(&mut a, id).await?;
            a.commit().await?;
            return Ok(receipt);
        }
        let limited: bool = sqlx::query_scalar("SELECT memory_background_limited($1,$2)")
            .bind(s.reference.scope.binding_id)
            .bind(&s.kind)
            .fetch_one(&mut *a.tx)
            .await?;
        if limited {
            sqlx::query("INSERT INTO memory_job_admission_skips(binding_id,kind,reason) VALUES($1,$2,'background_limit') ON CONFLICT(binding_id,kind,reason) DO UPDATE SET skips=memory_job_admission_skips.skips+1,last_seen=clock_timestamp()")
                .bind(s.reference.scope.binding_id).bind(&s.kind).execute(&mut *a.tx).await?;
            a.commit().await?;
            return Err(Error::Backpressure);
        }
        let (count,saves):(i64,i64)=sqlx::query_as("SELECT count(*),count(*) FILTER(WHERE kind IN ('memory.agent_write_judge','memory.candidate_judge')) FROM memory_jobs WHERE state IN ('queued','running') AND payload IS NOT NULL AND NOT memory_background_limited(binding_id,kind,checkpoint,id)").fetch_one(&mut *a.tx).await?;
        // Save judges have 32 additional reserved slots, even when an older
        // worker or an existing backlog has filled the ordinary queue.
        let save = matches!(
            s.kind.as_str(),
            "memory.agent_write_judge" | "memory.candidate_judge"
        );
        // A recovered/older backlog may already exceed max. It cannot take
        // the save reservation; only other saves can fill those 32 slots.
        if if save {
            count >= i64::from(max) + 32 && saves >= 32
        } else {
            count >= i64::from(max)
        } {
            sqlx::query("INSERT INTO memory_job_admission_skips(binding_id,kind,reason) VALUES($1,$2,'backpressure') ON CONFLICT(binding_id,kind,reason) DO UPDATE SET skips=memory_job_admission_skips.skips+1,last_seen=clock_timestamp()")
                .bind(s.reference.scope.binding_id).bind(&s.kind).execute(&mut *a.tx).await?;
            a.commit().await?;
            return Err(Error::Backpressure);
        }
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_jobs(id,binding_id,actor_id,kind,version,request_key,request_mac,reference,payload,lineages,incarnations,state) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,'queued')")
            .bind(id).bind(s.reference.scope.binding_id).bind(s.reference.scope.actor_id).bind(&s.kind).bind(s.version as i32).bind(s.idempotency_key).bind(mac).bind(serde_json::to_value(&s.reference)?).bind(&s.payload)
            .bind(s.reference.sources.iter().map(|r|r.lineage).collect::<Vec<_>>()).bind(s.reference.sources.iter().map(|r|r.incarnation).collect::<Vec<_>>()).execute(&mut *a.tx).await?;
        let r = receipt(&mut a, id).await?;
        a.commit().await?;
        Ok(r)
    }
}
pub(super) async fn receipt(a: &mut Access, id: Uuid) -> Result<Receipt> {
    let row=sqlx::query("SELECT id,revision,state,reason,attempts,checkpoint,dispatched FROM memory_jobs WHERE id=$1 AND binding_id=$2 AND actor_id=$3 FOR UPDATE")
        .bind(id).bind(a.scope.binding_id).bind(a.scope.actor_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
    Ok(Receipt {
        id: row.try_get("id")?,
        revision: row.try_get("revision")?,
        state: row.try_get("state")?,
        reason: row.try_get("reason")?,
        attempts: row.try_get("attempts")?,
        checkpoint: row.try_get("checkpoint")?,
        dispatched: row.try_get("dispatched")?,
    })
}
pub(super) fn submission(row: &sqlx::postgres::PgRow) -> Result<Submission> {
    Ok(Submission {
        version: row.try_get::<i32, _>("version")? as u32,
        kind: row.try_get("kind")?,
        reference: serde_json::from_value(row.try_get("reference")?)?,
        payload: row.try_get("payload")?,
        idempotency_key: row.try_get("request_key")?,
    })
}
