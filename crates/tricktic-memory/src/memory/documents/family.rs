//! Document source identity and owned-copy lifecycle for portable data jobs.
use super::*;
use crate::memory::{
    jobs,
    ports::Sources,
    store::items::{Confirmation, Preview},
};
use jobs::family::{Family, Registry};
use memory_protocol::memory::jobs::{Reference, SourceRef};
use serde_json::json;
use sqlx::{Postgres, Transaction};
use std::sync::Arc;

pub const FAMILY: &str = "D3.documents";
pub const COPIES: &[&str] = &[
    "memory_document_sources.source_ref",
    "memory_document_sources.title",
    "memory_document_sources.fingerprint",
    "memory_document_handoffs.excerpt",
    "memory_document_handoffs.excerpt_sha256",
    "memory_document_handoff_events",
    "memory_document_requests.request_key",
    "memory_document_requests.request_mac",
];
impl Documents {
    pub fn register_family(&self, registry: &mut Registry) -> jobs::Result<()> {
        registry.register(FAMILY, Arc::new(self.clone()))
    }
    pub async fn preview_erasure(&self, s: &Scope, f: &Fence, source: Uuid) -> Result<Preview> {
        let mut a = self.store.access(s, f, "memory.erase", false).await?;
        let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_document_sources WHERE id=$1 AND binding_id=$2 AND actor_id=$3)")
            .bind(source).bind(s.binding_id).bind(s.actor_id).fetch_one(&mut *a.tx).await?;
        if !exists {
            return Err(Error::NotFound);
        }
        let preview = a
            .preview("erasure", json!({"family":FAMILY,"source":source}))
            .await?;
        a.commit().await?;
        Ok(preview)
    }
    pub async fn fence_erasure(
        &self,
        s: &Scope,
        f: &Fence,
        source: Uuid,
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
            &json!({"family":FAMILY,"source":source}),
        )
        .await?;
        let row=sqlx::query("SELECT lineage,incarnation FROM memory_document_sources WHERE id=$1 AND binding_id=$2 AND actor_id=$3 FOR UPDATE")
            .bind(source).bind(s.binding_id).bind(s.actor_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id,source_incarnation) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(s.tenant_id).bind(s.binding_id).bind(job).bind(seq)
            .bind(row.try_get::<Uuid,_>("lineage")?).bind(row.try_get::<Uuid,_>("incarnation")?)
            .execute(&mut *a.tx).await?;
        sqlx::query("UPDATE memory_item_store_state SET deletion_watermark=$2 WHERE binding_id=$1")
            .bind(s.binding_id)
            .bind(seq)
            .execute(&mut *a.tx)
            .await?;
        a.advance().await?;
        a.commit().await
    }
}

pub struct DocumentSources;
#[async_trait::async_trait]
impl Sources for DocumentSources {
    async fn validate(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        r: &Reference,
        source: &SourceRef,
    ) -> jobs::Result<()> {
        let id = source
            .id
            .parse::<Uuid>()
            .map_err(|_| jobs::Error::Invalid)?;
        let row=sqlx::query("SELECT s.lineage,s.incarnation,s.policy_epochs,s.deletion_watermark FROM memory_document_sources s WHERE s.id=$1 AND s.tenant_id=$2 AND s.binding_id=$3 AND s.actor_id=$4 AND NOT s.erased AND s.source_ref IS NOT NULL AND NOT EXISTS(SELECT 1 FROM memory_document_exclusions x WHERE x.tenant_id=s.tenant_id AND x.scope_id=ANY(ARRAY[s.tenant_id,s.binding_id]) AND x.source_kind=s.source_kind AND ((x.match_kind='exact' AND x.pattern=s.source_ref) OR (x.match_kind='prefix' AND starts_with(s.source_ref,x.pattern)) OR (x.match_kind='glob' AND s.source_ref ~ x.pattern_regex))) FOR SHARE OF s")
            .bind(id).bind(r.scope.tenant_id).bind(r.scope.binding_id).bind(r.scope.actor_id)
            .fetch_optional(&mut **tx).await?.ok_or(jobs::Error::Denied)?;
        if source.revision != 1
            || source.lineage != row.try_get::<Uuid, _>("lineage")?
            || source.incarnation != row.try_get::<Uuid, _>("incarnation")?
            || r.fence.policy_epochs != row.try_get::<Vec<i64>, _>("policy_epochs")?
            || r.fence.deletion_watermark != row.try_get::<i64, _>("deletion_watermark")?
            || r.scope.scope_type != "project" && r.scope.scope_type != "global_user"
        {
            return Err(jobs::Error::Denied);
        }
        Ok(())
    }
}
#[async_trait::async_trait]
impl Family for Documents {
    async fn export_page(&self, s: &Scope, f: &Fence, after: Option<Uuid>) -> jobs::Result<Value> {
        let mut a = self.store.access(s, f, "memory.export", false).await?;
        let rows:Vec<(Uuid,Value)>=sqlx::query_as("SELECT h.id,jsonb_build_object('source',to_jsonb(d)-'source_mac'-'version_mac','handoff',to_jsonb(h)) FROM memory_document_handoffs h JOIN memory_document_sources d ON d.id=h.source_id WHERE d.binding_id=$1 AND d.actor_id=$2 AND ($3::uuid IS NULL OR h.id>$3) ORDER BY h.id LIMIT 101")
            .bind(s.binding_id).bind(s.actor_id).bind(after).fetch_all(&mut *a.tx).await?;
        let more = rows.len() > 100;
        let next = if more {
            rows.get(99).map(|r| r.0)
        } else {
            None
        };
        let items: Vec<Value> = rows.into_iter().take(100).map(|r| r.1).collect();
        a.commit().await?;
        Ok(json!({"family":FAMILY,"version":VERSION,"items":items,"next_after":next}))
    }
    async fn export_effects(
        &self,
        s: &Scope,
        f: &Fence,
        source: Uuid,
        after: i64,
    ) -> jobs::Result<Value> {
        let mut a = self.store.access(s, f, "memory.export", false).await?;
        let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',h.id,'chunk_index',h.chunk_index,'delivery_state',h.delivery_state,'safe_failure',h.safe_failure) FROM memory_document_handoffs h JOIN memory_document_sources d ON d.id=h.source_id WHERE d.id=$1 AND d.binding_id=$2 AND d.actor_id=$3 AND h.chunk_index>$4 ORDER BY h.chunk_index LIMIT 101")
            .bind(source).bind(s.binding_id).bind(s.actor_id).bind(after).fetch_all(&mut *a.tx).await?;
        let next = if rows.len() > 100 {
            rows.get(99).and_then(|r| r.get("chunk_index")).cloned()
        } else {
            None
        };
        a.commit().await?;
        Ok(json!({"items":rows.into_iter().take(100).collect::<Vec<_>>(),"next_after":next}))
    }
    async fn export_events(
        &self,
        s: &Scope,
        f: &Fence,
        after: Option<Uuid>,
    ) -> jobs::Result<Value> {
        let mut a = self.store.access(s, f, "memory.export", false).await?;
        let rows:Vec<(Uuid,Value)>=sqlx::query_as("SELECT id,item FROM (SELECT d.id,jsonb_build_object('kind','source','data',to_jsonb(d)-'source_mac'-'version_mac') AS item FROM memory_document_sources d WHERE d.binding_id=$1 AND d.actor_id=$2 UNION ALL SELECT r.id,jsonb_build_object('kind','request','data',to_jsonb(r)) AS item FROM memory_document_requests r WHERE r.binding_id=$1 AND r.actor_id=$2 UNION ALL SELECT e.id,jsonb_build_object('kind','handoff_event','data',to_jsonb(e)) AS item FROM memory_document_handoff_events e JOIN memory_document_sources d ON d.id=e.source_id WHERE d.binding_id=$1 AND d.actor_id=$2) records WHERE ($3::uuid IS NULL OR id>$3) ORDER BY id LIMIT 101")
            .bind(s.binding_id).bind(s.actor_id).bind(after).fetch_all(&mut *a.tx).await?;
        let next = if rows.len() > 100 {
            rows.get(99).map(|r| r.0)
        } else {
            None
        };
        let items: Vec<Value> = rows.into_iter().take(100).map(|r| r.1).collect();
        a.commit().await?;
        Ok(json!({"items":items,"next_after":next}))
    }
    async fn erase_batch(&self, s: &Scope, f: &Fence, job: Uuid) -> jobs::Result<bool> {
        self.verify_absent(s, f, job).await
    }
    async fn verify_absent(&self, s: &Scope, f: &Fence, job: Uuid) -> jobs::Result<bool> {
        let mut a = self.store.access(s, f, "memory.erase", false).await?;
        let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE binding_id=$1 AND job_id=$2)")
            .bind(s.binding_id).bind(job).fetch_one(&mut *a.tx).await?;
        if !exists {
            return Err(jobs::Error::NotFound);
        }
        let dirty:bool=sqlx::query_scalar("WITH owned AS (SELECT d.id,d.erased,d.source_ref,d.title,d.fingerprint FROM memory_document_sources d JOIN memory_item_erasure_fences f ON f.binding_id=d.binding_id AND (f.lineage_id=d.lineage OR f.source_incarnation=d.incarnation) WHERE f.binding_id=$1 AND f.job_id=$2) SELECT EXISTS(SELECT 1 FROM owned WHERE NOT erased OR source_ref IS NOT NULL OR title IS NOT NULL OR fingerprint IS NOT NULL) OR EXISTS(SELECT 1 FROM memory_document_handoffs h JOIN owned o ON o.id=h.source_id WHERE h.excerpt IS NOT NULL OR h.excerpt_sha256 IS NOT NULL) OR EXISTS(SELECT 1 FROM memory_document_requests r JOIN owned o ON o.id=r.source_id WHERE r.request_mac IS NOT NULL OR r.request_key NOT LIKE 'erased:%')")
            .bind(s.binding_id).bind(job).fetch_one(&mut *a.tx).await?;
        a.commit().await?;
        Ok(!dirty)
    }
}
