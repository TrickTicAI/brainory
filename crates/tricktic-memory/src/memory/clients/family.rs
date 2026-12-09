//! D8 portability excludes credentials, hashes, raw homes and native settings.
use super::*;
use crate::memory::{
    jobs,
    store::items::{Confirmation, Preview},
};
use jobs::family::{Family, Registry};
use std::sync::Arc;
pub const FAMILY: &str = "D8.clients_grants";
pub const COPIES: &[&str] = &[
    "memory_business_enrollments",
    "memory_clients.home",
    "memory_clients.report",
    "memory_clients.workspaces",
    "memory_clients.transcript_roots",
    "client.configuration",
    "client.capture_state",
];
impl Fleet {
    pub fn register_family(&self, r: &mut Registry) -> jobs::Result<()> {
        r.register(FAMILY, Arc::new(self.clone()))
    }
    pub async fn preview_erasure(&self, s: &Scope, f: &Fence, client: Uuid) -> Result<Preview> {
        let mut a = self.store.access(s, f, "memory.erase", false).await?;
        let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_clients WHERE id=$1 AND binding_id=$2 AND NOT erased)")
            .bind(client).bind(s.binding_id).fetch_one(&mut *a.tx).await?;
        if !exists {
            return Err(Error::NotFound);
        }
        let p = a
            .preview("erasure", json!({"family":FAMILY,"client":client}))
            .await?;
        a.commit().await?;
        Ok(p)
    }
    pub async fn fence_erasure(
        &self,
        s: &Scope,
        f: &Fence,
        client: Uuid,
        confirmation: Confirmation,
        job: Uuid,
        seq: i64,
    ) -> Result<()> {
        let mut a = self.store.access(s, f, "memory.erase", true).await?;
        if seq <= f.deletion_watermark {
            return Err(Error::Conflict);
        }
        a.confirm(
            "erasure",
            &confirmation,
            &json!({"family":FAMILY,"client":client}),
        )
        .await?;
        let generation:i64=sqlx::query_scalar("UPDATE memory_clients SET erased=true,revoked=true,report=NULL,workspaces='{}',transcript_roots='[]',cleanup_complete=false,revision=revision+1,generation=generation+1 WHERE id=$1 AND binding_id=$2 RETURNING generation")
            .bind(client).bind(s.binding_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        credentials::revoke(&mut a, client).await?;
        sqlx::query("DELETE FROM memory_business_enrollments e USING memory_client_credentials h,memory_facade_grants g WHERE h.client_id=$1 AND g.id=h.grant_id AND e.binding_id=$2 AND e.actor_id=g.actor_id")
            .bind(client).bind(s.binding_id).execute(&mut *a.tx).await?;
        sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id) VALUES($1,$2,$3,$4,$5)")
            .bind(s.tenant_id).bind(s.binding_id).bind(job).bind(seq).bind(client).execute(&mut *a.tx).await?;
        sqlx::query("UPDATE memory_client_commands SET state='failed' WHERE client_id=$1 AND state='pending'")
            .bind(client).execute(&mut *a.tx).await?;
        let mut fence = f.clone();
        fence.deletion_watermark = seq;
        sqlx::query("INSERT INTO memory_client_commands(id,client_id,binding_id,actor_id,request_key,action,generation,fence) VALUES($1,$2,$3,$4,$5,'revoke',$6,$7)")
            .bind(Uuid::new_v4()).bind(client).bind(s.binding_id).bind(s.actor_id).bind(format!("erase-{job}"))
            .bind(generation).bind(serde_json::to_value(fence)?).execute(&mut *a.tx).await?;
        sqlx::query("UPDATE memory_item_store_state SET deletion_watermark=$2 WHERE binding_id=$1")
            .bind(s.binding_id)
            .bind(seq)
            .execute(&mut *a.tx)
            .await?;
        a.advance().await?;
        a.commit().await
    }
}
#[async_trait::async_trait]
impl Family for Fleet {
    async fn export_page(&self, s: &Scope, f: &Fence, after: Option<Uuid>) -> jobs::Result<Value> {
        let mut a = self.store.access(s, f, "memory.export", false).await?;
        let mut rows:Vec<(Uuid,Value)>=sqlx::query_as("SELECT c.id,jsonb_build_object('id',c.id,'host_id',c.host_id,'revision',c.revision,'revoked',c.revoked,'erased',c.erased,'cleanup_complete',c.cleanup_complete,'business_enrollments',(SELECT coalesce(jsonb_agg(to_jsonb(e)),'[]') FROM memory_business_enrollments e JOIN memory_facade_grants eg ON eg.binding_id=e.binding_id AND eg.actor_id=e.actor_id JOIN memory_client_credentials ec ON ec.grant_id=eg.id WHERE ec.client_id=c.id),'workspace_identities',(SELECT coalesce(jsonb_agg(v),'[]') FROM jsonb_each(c.workspaces) e(k,v)),'grants',(SELECT coalesce(jsonb_agg(jsonb_build_object('id',g.id,'capabilities',g.capabilities,'read_only',g.read_only,'expires_at',g.expires_at,'revoked_at',g.revoked_at,'revision',g.revision)),'[]') FROM memory_client_credentials h JOIN memory_facade_grants g ON g.id=h.grant_id WHERE h.client_id=c.id)) FROM memory_clients c WHERE c.binding_id=$1 AND ($2::uuid IS NULL OR c.id>$2) ORDER BY c.id LIMIT 101")
            .bind(s.binding_id).bind(after).fetch_all(&mut *a.tx).await?;
        let more = rows.len() > 100;
        rows.truncate(100);
        let next = if more { rows.last().map(|r| r.0) } else { None };
        a.commit().await?;
        Ok(
            json!({"family":FAMILY,"items":rows.into_iter().map(|r|r.1).collect::<Vec<_>>(),"next_after":next,
            "managed_copies":"explicit_cleanup_ack_required"}),
        )
    }
    async fn export_effects(
        &self,
        s: &Scope,
        f: &Fence,
        _job: Uuid,
        _after: i64,
    ) -> jobs::Result<Value> {
        self.store
            .access(s, f, "memory.export", false)
            .await?
            .commit()
            .await?;
        Ok(json!({"effects":[],"next_checkpoint":null}))
    }
    async fn export_events(
        &self,
        s: &Scope,
        f: &Fence,
        after: Option<Uuid>,
    ) -> jobs::Result<Value> {
        let mut a = self.store.access(s, f, "memory.export", false).await?;
        let mut rows:Vec<(Uuid,Value)>=sqlx::query_as("SELECT id,jsonb_build_object('id',id,'client_id',client_id,'action',action,'generation',generation,'state',state,'created_at',created_at) FROM memory_client_commands WHERE binding_id=$1 AND ($2::uuid IS NULL OR id>$2) ORDER BY id LIMIT 101")
            .bind(s.binding_id).bind(after).fetch_all(&mut *a.tx).await?;
        let more = rows.len() > 100;
        rows.truncate(100);
        let next = if more { rows.last().map(|r| r.0) } else { None };
        a.commit().await?;
        Ok(json!({"events":rows.into_iter().map(|r|r.1).collect::<Vec<_>>(),"next_cursor":next}))
    }
    async fn erase_batch(&self, s: &Scope, f: &Fence, job: Uuid) -> jobs::Result<bool> {
        let mut a = self.store.access(s, f, "memory.erase", true).await?;
        let fenced:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE binding_id=$1 AND job_id=$2)")
            .bind(s.binding_id).bind(job).fetch_one(&mut *a.tx).await?;
        if !fenced {
            return Err(jobs::Error::Denied);
        }
        sqlx::query("UPDATE memory_clients SET report=NULL,home=NULL WHERE binding_id=$1 AND erased AND cleanup_complete AND id IN (SELECT lineage_id FROM memory_item_erasure_fences WHERE binding_id=$1 AND job_id=$2)")
            .bind(s.binding_id).bind(job).execute(&mut *a.tx).await?;
        a.commit().await?;
        self.verify_absent(s, f, job).await
    }
    async fn verify_absent(&self, s: &Scope, f: &Fence, job: Uuid) -> jobs::Result<bool> {
        let mut a = self.store.access(s, f, "memory.erase", false).await?;
        let (count,pending):(i64,i64)=sqlx::query_as("SELECT count(*),count(*) FILTER(WHERE c.home IS NOT NULL OR c.report IS NOT NULL OR NOT c.cleanup_complete OR EXISTS(SELECT 1 FROM memory_business_enrollments be JOIN memory_facade_grants bg ON bg.binding_id=be.binding_id AND bg.actor_id=be.actor_id JOIN memory_client_credentials bc ON bc.grant_id=bg.id WHERE bc.client_id=c.id)) FROM memory_clients c JOIN memory_item_erasure_fences e ON e.lineage_id=c.id AND e.binding_id=c.binding_id WHERE e.binding_id=$1 AND e.job_id=$2")
            .bind(s.binding_id).bind(job).fetch_one(&mut *a.tx).await?;
        a.commit().await?;
        Ok(count > 0 && pending == 0)
    }
}
