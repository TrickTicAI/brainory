//! D3 family adapter. Independent erasure ledger orchestration stays with 28.
use super::*;
use crate::memory::{
    jobs,
    store::items::{Confirmation, Preview},
};
use jobs::family::{Family, Registry};
use std::sync::Arc;
pub const FAMILY: &str = "D3.capture";
pub const COPIES: &[&str] = &[
    "memory_capture_sources.business_applicability",
    "memory_capture_sources.observation",
    "memory_capture_admissions.observation",
    "memory_capture_admissions.scope",
    "memory_capture_handoffs.payload",
    "memory_capture_handoffs.observation",
    "memory_capture_handoffs.request_mac",
    "memory_capture_requests.request_mac",
    "client.outbox",
    "client.quarantine",
];
impl Capture {
    pub fn register_family(&self, r: &mut Registry) -> jobs::Result<()> {
        r.register(FAMILY, Arc::new(self.clone()))
    }
    pub async fn preview_erasure(&self, s: &Scope, f: &Fence, source: Uuid) -> Result<Preview> {
        let mut a = self.store.access(s, f, "memory.erase", false).await?;
        let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_capture_sources WHERE id=$1 AND binding_id=$2 AND actor_id=$3)")
            .bind(source).bind(s.binding_id).bind(s.actor_id).fetch_one(&mut *a.tx).await?;
        if !exists {
            return Err(Error::NotFound);
        }
        let p = a
            .preview("erasure", json!({"family":FAMILY,"source":source}))
            .await?;
        a.commit().await?;
        Ok(p)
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
        let row=sqlx::query("SELECT lineage,incarnation FROM memory_capture_sources WHERE id=$1 AND binding_id=$2 AND actor_id=$3 FOR UPDATE")
            .bind(source).bind(s.binding_id).bind(s.actor_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id,source_incarnation) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(s.tenant_id).bind(s.binding_id).bind(job).bind(seq).bind(row.try_get::<Uuid,_>("lineage")?).bind(row.try_get::<Uuid,_>("incarnation")?).execute(&mut *a.tx).await?;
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
impl Family for Capture {
    async fn export_page(&self, s: &Scope, f: &Fence, after: Option<Uuid>) -> jobs::Result<Value> {
        if !s.sensitivities.iter().any(|v| v == "normal") {
            return Err(jobs::Error::Denied);
        }
        let mut a = self.store.access(s, f, "memory.export", false).await?;
        let rows:Vec<(Uuid,Value)>=sqlx::query_as("SELECT h.id,jsonb_build_object('id',h.id,'source_id',s.id,'payload',h.payload,'observation',h.observation,'start',h.start_offset,'end',h.end_offset,'phase',h.phase,'erased',s.erased,'requests',(SELECT coalesce(jsonb_agg(jsonb_build_object('key',r.request_key,'receipt_id',r.receipt_id)),'[]') FROM memory_capture_requests r WHERE r.receipt_id=h.id)) FROM memory_capture_handoffs h JOIN memory_capture_sources s ON s.id=h.source_id WHERE s.binding_id=$1 AND s.actor_id=$2 AND ($3::uuid IS NULL OR h.id>$3) ORDER BY h.id LIMIT 101")
            .bind(s.binding_id).bind(s.actor_id).bind(after).fetch_all(&mut *a.tx).await?;
        let more = rows.len() > 100;
        let next = if more {
            rows.get(99).map(|r| r.0)
        } else {
            None
        };
        let items: Vec<Value> = rows.into_iter().take(100).map(|r| r.1).collect();
        a.commit().await?;
        Ok(
            json!({"family":FAMILY,"version":VERSION,"items":items,"next_after":next,"managed_copies":"offline_client_ack_required"}),
        )
    }
    async fn export_effects(
        &self,
        s: &Scope,
        f: &Fence,
        source: Uuid,
        after: i64,
    ) -> jobs::Result<Value> {
        if !s.sensitivities.iter().any(|v| v == "normal") {
            return Err(jobs::Error::Denied);
        }
        let mut a = self.store.access(s, f, "memory.export", false).await?;
        let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('sequence',b.seq,'admission',to_jsonb(a),'id',b.id,'generation',b.generation,'start',b.start_offset,'end',b.end_offset,'reason',b.reason,'policy_epochs',b.policy_epochs) FROM memory_capture_boundaries b JOIN memory_capture_sources s ON s.id=b.source_id LEFT JOIN memory_capture_admissions a ON a.id=b.admission_id WHERE s.id=$1 AND s.binding_id=$2 AND s.actor_id=$3 AND b.seq>$4 ORDER BY b.seq LIMIT 101")
            .bind(source).bind(s.binding_id).bind(s.actor_id).bind(after).fetch_all(&mut *a.tx).await?;
        let more = rows.len() > 100;
        let next = if more {
            rows.get(99).and_then(|v| v.get("sequence")).cloned()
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
        if !s.sensitivities.iter().any(|v| v == "normal") {
            return Err(jobs::Error::Denied);
        }
        let mut a = self.store.access(s, f, "memory.export", false).await?;
        let rows:Vec<(Uuid,Value)>=sqlx::query_as("SELECT s.id,to_jsonb(s)-'fence' FROM memory_capture_sources s WHERE binding_id=$1 AND actor_id=$2 AND ($3::uuid IS NULL OR id>$3) ORDER BY id LIMIT 101")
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
        // The admission-serialized fence trigger performs the bounded source
        // closure atomically; this hook verifies its result, never skips copies.
        self.verify_absent(s, f, job).await
    }
    async fn verify_absent(&self, s: &Scope, f: &Fence, job: Uuid) -> jobs::Result<bool> {
        let mut a = self.store.access(s, f, "memory.erase", false).await?;
        let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE binding_id=$1 AND job_id=$2)")
            .bind(s.binding_id).bind(job).fetch_one(&mut *a.tx).await?;
        if !exists {
            return Err(jobs::Error::NotFound);
        }
        let dirty:bool=sqlx::query_scalar("WITH owned AS (SELECT s.id,s.erased,s.observation,s.business_applicability FROM memory_capture_sources s JOIN memory_item_erasure_fences f ON f.binding_id=s.binding_id AND (f.lineage_id=s.lineage OR f.source_incarnation=s.incarnation) WHERE f.binding_id=$1 AND f.job_id=$2) SELECT EXISTS(SELECT 1 FROM owned WHERE NOT erased OR observation<>'{}' OR (business_applicability IS NOT NULL AND business_applicability<>'{}')) OR EXISTS(SELECT 1 FROM memory_capture_handoffs h JOIN owned o ON h.source_id=o.id WHERE h.payload IS NOT NULL OR h.observation IS NOT NULL OR h.request_mac IS NOT NULL) OR EXISTS(SELECT 1 FROM memory_capture_admissions a JOIN owned o ON a.source_id=o.id WHERE a.observation<>'{}' OR a.scope<>'{}') OR EXISTS(SELECT 1 FROM memory_capture_requests r JOIN memory_capture_handoffs h ON h.id=r.receipt_id JOIN owned o ON o.id=h.source_id WHERE r.request_mac IS NOT NULL)")
            .bind(s.binding_id).bind(job).fetch_one(&mut *a.tx).await?;
        a.commit().await?;
        Ok(!dirty)
    }
}
