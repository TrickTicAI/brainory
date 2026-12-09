use super::*;
impl Fleet {
    /// Only the private authenticated host adapter may discover delivery targets.
    pub async fn pending_delivery(&self, s: &Scope, f: &Fence, id: Uuid) -> Result<Option<Uuid>> {
        let mut a = self
            .store
            .access(s, f, "memory.manage_clients", false)
            .await?;
        let value = admitted::pending_delivery(&mut a, id).await?;
        a.commit().await?;
        Ok(value)
    }

    /// A missing reply is not a terminal daemon rejection. Retain pending work
    /// for bounded retries after busy, timeout and lost transport.
    pub async fn delivery_failed(
        &self,
        s: &Scope,
        f: &Fence,
        id: Uuid,
        daemon: Uuid,
        reason: memory_protocol::memory::integration::DeliveryFailure,
    ) -> Result<()> {
        let mut a = self
            .store
            .access(s, f, "memory.manage_clients", true)
            .await?;
        admitted::delivery_failed(&mut a, id, daemon, reason).await?;
        a.commit().await
    }

    pub async fn request(
        &self,
        s: &Scope,
        f: &Fence,
        host: Uuid,
        action: Action,
        revision: i64,
        key: &str,
    ) -> Result<Uuid> {
        if key.is_empty() || key.len() > 128 {
            return Err(Error::Invalid);
        }
        let mut a = self
            .store
            .access(s, f, "memory.manage_clients", true)
            .await?;
        let id = admitted::request(&mut a, host, action, revision, key).await?;
        a.commit().await?;
        Ok(id)
    }

    /// Caller verifies the daemon principal; raw credentials never go to a UI.
    pub async fn delivery(&self, s: &Scope, f: &Fence, id: Uuid, daemon: Uuid) -> Result<Command> {
        let mut a = self
            .store
            .access(s, f, "memory.manage_clients", false)
            .await?;
        let value = admitted::delivery(&mut a, id, daemon).await?;
        a.commit().await?;
        Ok(value)
    }
}
