//! D5 retained context, source/history copies and receipts; one erasure ledger.
use super::*;
use crate::memory::jobs::{
    self,
    family::{Family, Registry},
};
pub const FAMILY: &str = "D5.context";
pub const REGISTRATION: crate::memory::store::items::family::FamilyRegistration =
    crate::memory::store::items::family::FamilyRegistration {
        family: FAMILY,
        schema_version: 1,
        owner: "EX-CORE-20",
        hooks: &[
            "enumerate",
            "export_page",
            "preview_erasure",
            "fence",
            "erase_batch",
            "verify_absent",
            "apply_restore_ledger",
        ],
        copies: &[
            "memory_context_adapters.payload",
            "memory_context_packs.payload",
            "memory_context_packs.sources",
            "memory_context_packs.request_mac",
            "memory_context_ready.payload",
        ],
        evidence: "memory::context::tests",
    };
impl Context {
    pub fn register_family(&self, r: &mut Registry) -> jobs::Result<()> {
        r.register(FAMILY, Arc::new(self.clone()))
    }
    pub async fn enumerate(&self, s: &Scope, f: &Fence) -> Result<Value> {
        self.enumerate_page(s, f, None).await
    }
    pub async fn enumerate_page(&self, s: &Scope, f: &Fence, after: Option<Uuid>) -> Result<Value> {
        let mut a = self.store.access(s, f, "memory.erase", false).await?;
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM memory_context_packs WHERE binding_id=$1 AND actor_id=$2",
        )
        .bind(s.binding_id)
        .bind(s.actor_id)
        .fetch_one(&mut *a.tx)
        .await?;
        let adapters:i64=sqlx::query_scalar("SELECT count(*) FROM memory_context_adapters WHERE binding_id=$1 AND tenant_id=$2 AND sensitivity=ANY($3)").bind(s.binding_id).bind(s.tenant_id).bind(&s.sensitivities).fetch_one(&mut *a.tx).await?;
        let mut selectors: Vec<Value> = sqlx::query_scalar("SELECT selector FROM (SELECT id,jsonb_build_object('id',id,'kind','pack','lineage',id,'source_incarnation',id,'dependent_lineages',lineages,'dependent_incarnations',incarnations) selector FROM memory_context_packs WHERE binding_id=$1 AND actor_id=$2 UNION ALL SELECT id,jsonb_build_object('id',id,'kind','adapter','lineage',lineage,'source_incarnation',incarnation) selector FROM memory_context_adapters WHERE binding_id=$1 AND tenant_id=$3 AND sensitivity=ANY($4)) x WHERE ($5::uuid IS NULL OR id>$5) ORDER BY id LIMIT 51")
            .bind(s.binding_id).bind(s.actor_id).bind(s.tenant_id).bind(&s.sensitivities).bind(after).fetch_all(&mut *a.tx).await?;
        let more = selectors.len() > 50;
        selectors.truncate(50);
        let next = selectors.last().map(|v| v["id"].clone());
        let value = json!({"family":FAMILY,"selectors":selectors,"packs":count,"adapters":adapters,"next_cursor":if more {next}else{None},"capped":more,"snapshot_revision":a.snapshot,"deletion_watermark":f.deletion_watermark,"copies":REGISTRATION.copies,"external_exclusions":["original_git","original_board_history","independent_transcripts","Metrix_launch_intake_CRM_companions"]});
        a.commit().await?;
        Ok(value)
    }
    pub async fn apply_restore_ledger(&self, s: &Scope, f: &Fence, head: i64) -> jobs::Result<()> {
        if head != f.deletion_watermark {
            return Err(jobs::Error::Conflict);
        }
        let mut a = self.store.access(s, f, "memory.erase", false).await?;
        let ids:Vec<Uuid>=sqlx::query_scalar("SELECT DISTINCT job_id FROM memory_item_erasure_fences WHERE tenant_id=$1 AND binding_id=$2 AND ledger_seq<=$3").bind(s.tenant_id).bind(s.binding_id).bind(head).fetch_all(&mut *a.tx).await?;
        a.commit().await?;
        for id in ids {
            let mut done = false;
            for _ in 0..1000 {
                if self.erase_batch(s, f, id).await? {
                    done = true;
                    break;
                }
            }
            if !done {
                return Err(jobs::Error::Unavailable);
            }
        }
        Ok(())
    }
}
#[async_trait::async_trait]
impl Family for Context {
    async fn export_page(&self, s: &Scope, f: &Fence, after: Option<Uuid>) -> jobs::Result<Value> {
        let mut a = self.store.access(s, f, "memory.export", false).await?;
        let rows:Vec<(Uuid,String)>=sqlx::query_as("SELECT id,pack_id FROM memory_context_packs WHERE binding_id=$1 AND actor_id=$2 AND ($3::uuid IS NULL OR id>$3) ORDER BY id LIMIT 51").bind(s.binding_id).bind(s.actor_id).bind(after).fetch_all(&mut *a.tx).await?;
        let more = rows.len() > 50;
        let mut last = None;
        let mut packs = vec![];
        for (id, pack) in rows.into_iter().take(50) {
            last = Some(id);
            let (_, copy) = sources::load_pack(&mut a, &pack, true).await?;
            packs.push(json!({"id":id,"pack_id":pack,"copy":copy,"evidence_state":if copy.is_some(){"available"}else{"unavailable"}}));
        }
        a.commit().await?;
        Ok(
            json!({"family":FAMILY,"packs":packs,"next_cursor":if more{last}else{None},"adapters_hook":"export_adapters"}),
        )
    }
    async fn export_effects(
        &self,
        s: &Scope,
        f: &Fence,
        id: Uuid,
        after: i64,
    ) -> jobs::Result<Value> {
        if !(0..=100000).contains(&after) {
            return Err(jobs::Error::Invalid);
        }
        let mut a = self.store.access(s, f, "memory.export", false).await?;
        let pack:String=sqlx::query_scalar("SELECT pack_id FROM memory_context_packs WHERE id=$1 AND binding_id=$2 AND actor_id=$3").bind(id).bind(s.binding_id).bind(s.actor_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        let (_, copy) = sources::load_pack(&mut a, &pack, true).await?;
        let mut rows: Vec<Value> = if copy.is_some() {
            sqlx::query_scalar("SELECT jsonb_build_object('receipt_id',d.id,'surface',d.surface,'sequence',d.sequence,'source_id',d.source_id,'observation_id',d.observation_id,'created_at',d.created_at,'task_ready',e.payload) FROM memory_context_deliveries d LEFT JOIN memory_context_ready e ON e.delivery_id=d.id WHERE d.pack_id=$1 ORDER BY d.id OFFSET $2 LIMIT 51").bind(id).bind(after).fetch_all(&mut *a.tx).await?
        } else {
            vec![]
        };
        let more = rows.len() > 50;
        rows.truncate(50);
        a.commit().await?;
        Ok(
            json!({"pack_id":pack,"deliveries":rows,"next_checkpoint":if more {Some(after+50)}else{None},"evidence_state":if copy.is_some(){"available"}else{"unavailable"}}),
        )
    }
    async fn export_events(
        &self,
        s: &Scope,
        f: &Fence,
        after: Option<Uuid>,
    ) -> jobs::Result<Value> {
        self.export_adapters(s, f, after).await.map_err(Into::into)
    }
    async fn erase_batch(&self, s: &Scope, f: &Fence, job: Uuid) -> jobs::Result<bool> {
        let mut a = self.store.access(s, f, "memory.erase", true).await?;
        let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1 AND binding_id=$2 AND job_id=$3)").bind(s.tenant_id).bind(s.binding_id).bind(job).fetch_one(&mut *a.tx).await?;
        if !exists {
            return Err(jobs::Error::Denied);
        }
        sqlx::query("UPDATE memory_context_packs SET payload=NULL,sources=NULL,scope=NULL,fence=NULL,request_mac=NULL WHERE id IN (SELECT p.id FROM memory_context_packs p WHERE p.binding_id=$1 AND EXISTS(SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=$2 AND e.job_id=$3 AND (e.lineage_id=ANY(p.lineages) OR e.source_incarnation=ANY(p.incarnations))) AND (p.payload IS NOT NULL OR p.sources IS NOT NULL OR p.request_mac IS NOT NULL) ORDER BY p.id LIMIT 50)").bind(s.binding_id).bind(s.tenant_id).bind(job).execute(&mut *a.tx).await?;
        sqlx::query("UPDATE memory_context_adapters SET payload=NULL WHERE id IN (SELECT x.id FROM memory_context_adapters x WHERE x.binding_id=$1 AND x.tenant_id=$2 AND x.payload IS NOT NULL AND EXISTS(SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=$2 AND e.job_id=$3 AND (e.lineage_id=x.lineage OR e.source_incarnation=x.incarnation)) ORDER BY x.id LIMIT 50)").bind(s.binding_id).bind(s.tenant_id).bind(job).execute(&mut *a.tx).await?;
        sqlx::query("UPDATE memory_context_ready SET payload=NULL WHERE delivery_id IN (SELECT d.id FROM memory_context_deliveries d JOIN memory_context_packs p ON p.id=d.pack_id WHERE p.binding_id=$1 AND p.payload IS NULL)").bind(s.binding_id).execute(&mut *a.tx).await?;
        a.commit().await?;
        self.verify_absent(s, f, job).await
    }
    async fn verify_absent(&self, s: &Scope, f: &Fence, job: Uuid) -> jobs::Result<bool> {
        let mut a = self.store.access(s, f, "memory.erase", false).await?;
        let (exists,remaining):(bool,bool)=sqlx::query_as("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1 AND binding_id=$2 AND job_id=$3),EXISTS(SELECT 1 FROM memory_context_packs p WHERE p.binding_id=$2 AND EXISTS(SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=$1 AND e.job_id=$3 AND (e.lineage_id=ANY(p.lineages) OR e.source_incarnation=ANY(p.incarnations))) AND (p.payload IS NOT NULL OR p.sources IS NOT NULL OR p.scope IS NOT NULL OR p.fence IS NOT NULL OR p.request_mac IS NOT NULL OR EXISTS(SELECT 1 FROM memory_context_ready r JOIN memory_context_deliveries d ON d.id=r.delivery_id WHERE d.pack_id=p.id AND r.payload IS NOT NULL))) OR EXISTS(SELECT 1 FROM memory_context_adapters x WHERE x.binding_id=$2 AND x.tenant_id=$1 AND x.payload IS NOT NULL AND EXISTS(SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=$1 AND e.job_id=$3 AND (e.lineage_id=x.lineage OR e.source_incarnation=x.incarnation)))").bind(s.tenant_id).bind(s.binding_id).bind(job).fetch_one(&mut *a.tx).await?;
        a.commit().await?;
        Ok(exists && !remaining)
    }
}
impl Context {
    pub async fn export_adapters(
        &self,
        s: &Scope,
        f: &Fence,
        after: Option<Uuid>,
    ) -> Result<Value> {
        let mut a = self.store.access(s, f, "memory.export", false).await?;
        let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',id,'revision',revision,'lineage',lineage,'incarnation',incarnation,'sensitivity',sensitivity,'payload',payload) FROM memory_context_adapters x WHERE x.tenant_id=$1 AND x.binding_id=$2 AND x.sensitivity=ANY($3) AND ($4::uuid IS NULL OR x.id>$4) AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences e WHERE e.tenant_id=x.tenant_id AND (e.lineage_id=x.lineage OR e.source_incarnation=x.incarnation)) ORDER BY id LIMIT 51").bind(s.tenant_id).bind(s.binding_id).bind(&s.sensitivities).bind(after).fetch_all(&mut *a.tx).await?;
        let more = rows.len() > 50;
        let rows: Vec<_> = rows.into_iter().take(50).collect();
        let next = rows.last().map(|v| v["id"].clone());
        a.commit().await?;
        Ok(json!({"adapters":rows,"next_cursor":if more{next}else{None}}))
    }
}
