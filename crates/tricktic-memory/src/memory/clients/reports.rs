use super::*;
impl Fleet {
    /// The host adapter supplies authenticated daemon identity; no browser route.
    pub async fn connection(
        &self,
        s: &Scope,
        f: &Fence,
        host: Uuid,
        daemon: Uuid,
        online: bool,
    ) -> Result<()> {
        let mut a = self
            .store
            .access(s, f, "memory.manage_clients", false)
            .await?;
        admitted::connection(&mut a, host, daemon, online).await?;
        a.commit().await
    }
    pub async fn acknowledge(
        &self,
        s: &Scope,
        f: &Fence,
        daemon: Uuid,
        request: Uuid,
        report: Report,
    ) -> Result<()> {
        let mut a = self
            .store
            .access(s, f, "memory.manage_clients", false)
            .await?;
        admitted::acknowledge(&mut a, daemon, request, report).await?;
        a.commit().await
    }
    pub async fn hosts(&self, s: &Scope, f: &Fence) -> Result<Value> {
        let mut a = self
            .store
            .access(s, f, "memory.manage_clients", false)
            .await?;
        let rows:Vec<Uuid>=sqlx::query_scalar("SELECT host_id FROM memory_clients WHERE binding_id=$1 AND NOT erased ORDER BY host_id LIMIT 51")
            .bind(s.binding_id).fetch_all(&mut *a.tx).await?;
        if rows.len() > 50 {
            return Err(Error::Incomplete);
        }
        a.commit().await?;
        Ok(
            json!({"items":rows.into_iter().map(|id|json!({"host":{"id":id,"hostname":id.to_string()},"daemon":{"capabilities":[CAPABILITY]}})).collect::<Vec<_>>()}),
        )
    }
    pub async fn status(&self, s: &Scope, f: &Fence, host: Uuid) -> Result<Value> {
        let mut a = self
            .store
            .access(s, f, "memory.manage_clients", false)
            .await?;
        let value = admitted::status(&mut a, host).await?;
        a.commit().await?;
        Ok(value)
    }
}
pub(super) fn bundle_revision() -> &'static str {
    include_str!("../../../../../clients/agent/installer/bundle-revision.txt").trim()
}
