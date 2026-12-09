//! Idempotency for evidence leaves; candidate provenance retains its own type.
use super::*;
use serde_json::json;
impl Access {
    /// Recall evidence can contain the explicitly labelled candidate tier. Preserve
    /// that provenance without treating a candidate as an accepted immutable item.
    pub(in crate::memory) async fn authorize_evidence_source(&mut self, id: &str) -> Result<()> {
        match self.stored(id).await {
            Ok(row) => {
                self.hydrate(row).await?;
            }
            Err(Error::NotFound) => {
                let c = self.candidate(id).await?;
                let mut lineages = c.proposal.record.lineage_parents.clone();
                lineages.push(c.proposal.record.lineage_id);
                let sources = c
                    .proposal
                    .sources
                    .iter()
                    .map(|s| s.incarnation_id)
                    .collect::<Vec<_>>();
                self.check_write_fences(&lineages, &sources).await?;
                if let Some(id) = c.proposal.admission_id {
                    let allowed: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_write_admissions WHERE id=$1 AND binding_id=$2 AND NOT excluded AND revoked_at IS NULL)")
                    .bind(id).bind(self.scope.binding_id).fetch_one(&mut *self.tx).await?;
                    if !allowed {
                        return Err(Error::NotFound);
                    }
                }
            }
            Err(e) => return Err(e),
        }
        Ok(())
    }

    pub(in crate::memory) async fn replay_effect(
        &mut self,
        key: &str,
        digest: &str,
    ) -> Result<Option<Value>> {
        if key.is_empty() || key.len() > 128 {
            return Err(Error::Invalid);
        }
        let row:Option<(Option<String>,Vec<String>,Option<Value>)>=sqlx::query_as("SELECT digest,item_ids,payload FROM memory_effect_receipts WHERE binding_id=$1 AND actor_id=$2 AND authority_epoch=$3 AND request_key=$4")
   .bind(self.scope.binding_id).bind(self.scope.actor_id).bind(self.scope.authority_epoch).bind(key).fetch_optional(&mut *self.tx).await?;
        let Some((saved, ids, value)) = row else {
            return Ok(None);
        };
        if saved.as_deref() != Some(digest) {
            return Err(Error::Conflict);
        }
        for id in ids {
            self.authorize_evidence_source(&id).await?;
        }
        Ok(Some(value.ok_or(Error::NotFound)?))
    }
    pub(in crate::memory) async fn save_effect(
        &mut self,
        key: &str,
        digest: &str,
        ids: Vec<String>,
        mut value: Value,
    ) -> Result<Value> {
        let id = Uuid::new_v4();
        value["receipt_id"] = json!(id);
        sqlx::query("INSERT INTO memory_effect_receipts(binding_id,actor_id,authority_epoch,request_key,receipt_id,digest,item_ids,payload) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
   .bind(self.scope.binding_id).bind(self.scope.actor_id).bind(self.scope.authority_epoch).bind(key).bind(id).bind(digest).bind(ids).bind(&value).execute(&mut *self.tx).await?;
        Ok(value)
    }
}
