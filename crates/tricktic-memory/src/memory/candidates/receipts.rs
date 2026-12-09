use super::*;
use hmac::{Hmac, Mac};
use sha2::Sha256;
impl Access {
    pub(in crate::memory) fn request_mac(&self, payload: &Value) -> Result<String> {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(self.secret.as_bytes()).map_err(|_| Error::Invalid)?;
        mac.update(&serde_json::to_vec(payload)?);
        Ok(hex::encode(mac.finalize().into_bytes()))
    }
    pub(in crate::memory) async fn replay(
        &mut self,
        key: &str,
        digest: &str,
    ) -> Result<Option<Value>> {
        if key.is_empty() || key.len() > 128 {
            return Err(Error::Invalid);
        }
        let row:Option<(Option<String>,Vec<String>,Option<Value>)>=sqlx::query_as("SELECT request_mac,candidate_ids,payload FROM memory_write_receipts WHERE binding_id=$1 AND actor_id=$2 AND authority_epoch=$3 AND idempotency_key=$4")
            .bind(self.scope.binding_id).bind(self.scope.actor_id).bind(self.scope.authority_epoch).bind(key).fetch_optional(&mut *self.tx).await?;
        let Some((saved, ids, payload)) = row else {
            return Ok(None);
        };
        if saved.as_deref() != Some(digest) {
            return Err(Error::Conflict);
        }
        for id in ids {
            let c = self.candidate(&id).await?;
            if self.scope.actor_kind != ActorKind::Owner {
                self.candidate_source_admission(&c).await?;
            }
        }
        Ok(Some(payload.ok_or(Error::NotFound)?))
    }
    pub(in crate::memory) async fn save_receipt(
        &mut self,
        key: &str,
        digest: &str,
        ids: Vec<String>,
        mut result: Value,
    ) -> Result<Value> {
        let receipt = Uuid::new_v4();
        result["receipt_id"] = json!(receipt);
        sqlx::query("INSERT INTO memory_write_receipts(binding_id,actor_id,authority_epoch,idempotency_key,receipt_id,request_mac,candidate_ids,payload) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
            .bind(self.scope.binding_id).bind(self.scope.actor_id).bind(self.scope.authority_epoch).bind(key).bind(receipt).bind(digest).bind(ids).bind(&result).execute(&mut *self.tx).await?;
        Ok(result)
    }
}
