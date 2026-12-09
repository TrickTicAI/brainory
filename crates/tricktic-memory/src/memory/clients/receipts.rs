//! Resumable, scoped receipts contain metadata only.
use super::*;
impl Fleet {
    pub async fn receipt(&self, s: &Scope, f: &Fence, id: Uuid) -> Result<Value> {
        let mut a = self
            .store
            .access(s, f, "memory.manage_clients", false)
            .await?;
        let value = admitted::receipt(&mut a, id).await?;
        a.commit().await?;
        Ok(value)
    }
}
