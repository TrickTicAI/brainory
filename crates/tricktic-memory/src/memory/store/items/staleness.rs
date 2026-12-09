//! Metrix EXQ-09 staleness signal for one current item. Evidence only: the
//! item, its trust and its history are unchanged; recall reports the flag.
use super::*;
use serde_json::json;
impl ItemStore {
    pub async fn staleness_signal(
        &self,
        scope: &Scope,
        fence: &Fence,
        id: &str,
        body: &Value,
    ) -> Result<Value> {
        let flag = match &body["flag"] {
            Value::Null => None,
            Value::String(f) => match f.trim() {
                "" | "ok" | "fresh" | "clear" => None,
                "stale" => Some("stale"),
                "contradicted" => Some("contradicted"),
                _ => return Err(Error::Invalid),
            },
            _ => return Err(Error::Invalid),
        };
        let mut a = self
            .access(scope, fence, "memory.manage_content", true)
            .await?;
        let row = a.stored(id).await?;
        if row.recorded_until.is_some() {
            return Err(Error::NotFound);
        }
        let v = a.hydrate(row).await?;
        if v.record.status != "active" {
            return Err(Error::NotFound);
        }
        // The caller's free-text reason is not kept: this evidence table is
        // outside the erasure closure, so it holds no content.
        sqlx::query("INSERT INTO memory_maintenance_evidence(id,binding_id,item_id,item_revision,action,evidence) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(binding_id,item_id,item_revision,action) DO UPDATE SET evidence=EXCLUDED.evidence,created_at=clock_timestamp()")
            .bind(Uuid::new_v4()).bind(scope.binding_id).bind(&v.record.id).bind(v.record.revision)
            .bind(flag.unwrap_or("staleness_cleared")).bind(json!({"source":"staleness_signal","actor_id":scope.actor_id}))
            .execute(&mut *a.tx).await?;
        a.advance().await?;
        a.commit().await?;
        Ok(json!({"item_id":v.record.id,"staleness_flag":flag,"updated":true}))
    }
}
