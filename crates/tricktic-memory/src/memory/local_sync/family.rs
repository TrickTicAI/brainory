//! D3 local-source lineage and opaque sync receipts; no retry content copy.
use super::*;
use crate::memory::{
    jobs::{
        self,
        family::{Family, Registry},
    },
    ports::Sources,
    store::items::{Confirmation, Preview},
};
use memory_protocol::memory::jobs::{Reference, SourceRef};
use sqlx::{Postgres, Transaction};
use std::sync::Arc;
pub const FAMILY: &str = "D3.local_sync";
pub const COPIES: &[&str] = &[
    "memory_local_sources.path",
    "memory_local_sources.fingerprint",
    "memory_local_sources.item_id",
    "memory_local_receipts.request_key",
    "memory_local_receipts.request_mac",
    "memory_local_admissions.observation",
    "memory_item_versions.payload.local_sync",
    "memory_item_sources.payload",
];
impl LocalSync {
    pub fn register_family(&self, r: &mut Registry) -> jobs::Result<()> {
        r.register(FAMILY, Arc::new(self.clone()))
    }
    pub async fn preview_erasure(&self, s: &Scope, f: &Fence, source: Uuid) -> Result<Preview> {
        let mut a = self.store.access(s, f, "memory.erase", false).await?;
        let row = sqlx::query(
            "SELECT incarnation,item_id FROM memory_local_sources WHERE id=$1 AND binding_id=$2",
        )
        .bind(source)
        .bind(s.binding_id)
        .fetch_optional(&mut *a.tx)
        .await?
        .ok_or(Error::NotFound)?;
        if row.try_get::<Option<String>, _>("item_id")?.is_some() {
            let incarnation_id = row.try_get("incarnation")?;
            a.commit().await?;
            return self
                .store
                .preview_erasure(
                    s,
                    f,
                    crate::memory::store::items::family::Selector::Source { incarnation_id },
                )
                .await;
        }
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM memory_local_sources WHERE id=$1 AND binding_id=$2)",
        )
        .bind(source)
        .bind(s.binding_id)
        .fetch_one(&mut *a.tx)
        .await?;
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
        c: Confirmation,
        job: Uuid,
        seq: i64,
    ) -> Result<()> {
        let mut a = self.store.access(s, f, "memory.erase", true).await?;
        let row = sqlx::query(
            "SELECT incarnation,item_id FROM memory_local_sources WHERE id=$1 AND binding_id=$2",
        )
        .bind(source)
        .bind(s.binding_id)
        .fetch_optional(&mut *a.tx)
        .await?
        .ok_or(Error::NotFound)?;
        let previous:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_jobs WHERE binding_id=$1 AND job_id=$2)")
            .bind(s.binding_id).bind(job).fetch_one(&mut *a.tx).await?;
        if row.try_get::<Option<String>, _>("item_id")?.is_some() || previous {
            let incarnation_id = row.try_get("incarnation")?;
            a.commit().await?;
            self.store
                .fence(
                    s,
                    f,
                    crate::memory::store::items::family::Selector::Source { incarnation_id },
                    c,
                    job,
                    seq,
                )
                .await?;
            return Ok(());
        }
        if seq <= f.deletion_watermark {
            return Err(Error::Conflict);
        }
        a.confirm("erasure", &c, &json!({"family":FAMILY,"source":source}))
            .await?;
        let row=sqlx::query("SELECT lineage,incarnation FROM memory_local_sources WHERE id=$1 AND binding_id=$2 FOR UPDATE").bind(source).bind(s.binding_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id,source_incarnation) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(s.tenant_id).bind(s.binding_id).bind(job).bind(seq).bind(row.try_get::<Uuid,_>("lineage")?).bind(row.try_get::<Uuid,_>("incarnation")?).execute(&mut *a.tx).await?;
        sqlx::query("UPDATE memory_item_store_state SET deletion_watermark=$2 WHERE binding_id=$1")
            .bind(s.binding_id)
            .bind(seq)
            .execute(&mut *a.tx)
            .await?;
        a.advance().await?;
        sqlx::query("DELETE FROM memory_item_previews WHERE binding_id=$1")
            .bind(s.binding_id)
            .execute(&mut *a.tx)
            .await?;
        a.commit().await
    }
}
pub struct LocalSources;
#[async_trait::async_trait]
impl Sources for LocalSources {
    async fn validate(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        r: &Reference,
        s: &SourceRef,
    ) -> jobs::Result<()> {
        let id = s.id.parse::<Uuid>().map_err(|_| jobs::Error::Invalid)?;
        let row=sqlx::query("SELECT s.*,r.observation,r.workspace_id FROM memory_local_sources s JOIN memory_local_roots r ON r.id=s.root_id WHERE s.id=$1 AND s.tenant_id=$2 AND s.binding_id=$3 AND NOT s.erased AND NOT r.retired AND NOT s.requires_review AND s.fingerprint IS NOT NULL AND EXISTS(SELECT 1 FROM memory_item_versions v WHERE v.tenant_id=s.tenant_id AND v.id=s.item_id AND v.is_latest AND v.status='active' AND v.payload IS NOT NULL AND NOT EXISTS(SELECT 1 FROM memory_item_erasure_fences f WHERE f.tenant_id=v.tenant_id AND f.lineage_id=v.lineage_id)) AND (r.actor_id=$4 OR $5) AND NOT EXISTS(SELECT 1 FROM memory_local_exclusions x WHERE x.tenant_id=s.tenant_id AND x.scope_id=ANY(ARRAY[s.tenant_id,s.binding_id]) AND (x.repository_id IS NULL OR x.repository_id=$6) AND (x.workspace_id IS NULL OR x.workspace_id=r.workspace_id) AND ((x.match_kind='exact' AND x.pattern=substring(s.path FROM length(r.directory)+2)) OR (x.match_kind='prefix' AND starts_with(substring(s.path FROM length(r.directory)+2),x.pattern)))) AND NOT EXISTS(SELECT 1 FROM memory_document_exclusions x WHERE x.tenant_id=s.tenant_id AND x.scope_id=ANY(ARRAY[s.tenant_id,s.binding_id]) AND x.source_kind='path' AND ((x.match_kind='exact' AND x.pattern=s.path) OR (x.match_kind='prefix' AND starts_with(s.path,x.pattern)) OR (x.match_kind='glob' AND s.path ~ x.pattern_regex))) FOR SHARE OF s,r")
            .bind(id).bind(r.scope.tenant_id).bind(r.scope.binding_id).bind(r.scope.actor_id).bind(r.scope.actor_kind==ActorKind::Owner).bind(r.scope.repository_id).fetch_optional(&mut **tx).await?.ok_or(jobs::Error::Denied)?;
        let observation: Observation = serde_json::from_value(row.try_get("observation")?)?;
        if s.revision != row.try_get::<i64, _>("revision")?
            || s.lineage != row.try_get::<Uuid, _>("lineage")?
            || s.incarnation != row.try_get::<Uuid, _>("incarnation")?
            || r.fence.policy_epochs != row.try_get::<Vec<i64>, _>("policy_epochs")?
            || r.fence.deletion_watermark != row.try_get::<i64, _>("deletion_watermark")?
            || r.workspace_id != Some(observation.workspace_id)
            || r.observation_id != Some(observation.id)
            || r.scope.repository_id != Some(observation.repository_id)
        {
            return Err(jobs::Error::Denied);
        }
        Ok(())
    }
}
#[async_trait::async_trait]
impl Family for LocalSync {
    async fn export_page(&self, s: &Scope, f: &Fence, after: Option<Uuid>) -> jobs::Result<Value> {
        let mut a = self.store.access(s, f, "memory.export", false).await?;
        let rows:Vec<(Uuid,Value)>=sqlx::query_as("SELECT id,to_jsonb(s) FROM memory_local_sources s WHERE binding_id=$1 AND ($2::uuid IS NULL OR id>$2) ORDER BY id LIMIT 101")
            .bind(s.binding_id).bind(after).fetch_all(&mut *a.tx).await?;
        a.commit().await?;
        Ok(page(rows))
    }
    async fn export_effects(
        &self,
        s: &Scope,
        f: &Fence,
        source: Uuid,
        after: i64,
    ) -> jobs::Result<Value> {
        let mut a = self.store.access(s, f, "memory.export", false).await?;
        let rows:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(r)-'request_mac' FROM memory_local_receipts r JOIN memory_local_sources s ON s.id=r.source_id WHERE s.binding_id=$1 AND s.id=$2 AND r.event_sequence>$3 ORDER BY r.event_sequence LIMIT 101")
            .bind(s.binding_id).bind(source).bind(after).fetch_all(&mut *a.tx).await?;
        let next = if rows.len() > 100 {
            rows.get(99).and_then(|r| r.get("event_sequence")).cloned()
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
        let rows:Vec<(Uuid,Value)>=sqlx::query_as("SELECT id,payload FROM (SELECT r.id,jsonb_build_object('kind','root','data',to_jsonb(r)) payload FROM memory_local_roots r WHERE binding_id=$1 UNION ALL SELECT a.id,jsonb_build_object('kind','admission','data',to_jsonb(a)) FROM memory_local_admissions a JOIN memory_local_sources s ON s.id=a.source_id WHERE s.binding_id=$1 UNION ALL SELECT r.id,jsonb_build_object('kind','receipt','data',to_jsonb(r)-'request_mac') FROM memory_local_receipts r JOIN memory_local_sources s ON s.id=r.source_id WHERE s.binding_id=$1 UNION ALL SELECT x.id,jsonb_build_object('kind','exclusion','data',to_jsonb(x)) FROM memory_local_exclusions x WHERE x.tenant_id=$3 AND x.scope_id=ANY(ARRAY[$1,$3])) events WHERE ($2::uuid IS NULL OR id>$2) ORDER BY id LIMIT 101")
            .bind(s.binding_id).bind(after).bind(s.tenant_id).fetch_all(&mut *a.tx).await?;
        a.commit().await?;
        Ok(page(rows))
    }
    async fn erase_batch(&self, s: &Scope, f: &Fence, job: Uuid) -> jobs::Result<bool> {
        self.store.erase_batch(s, f, job, 100).await?;
        self.verify_absent(s, f, job).await
    }
    async fn verify_absent(&self, s: &Scope, f: &Fence, job: Uuid) -> jobs::Result<bool> {
        let mut a = self.store.access(s, f, "memory.erase", false).await?;
        let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE binding_id=$1 AND job_id=$2)").bind(s.binding_id).bind(job).fetch_one(&mut *a.tx).await?;
        if !exists {
            return Err(jobs::Error::NotFound);
        }
        let dirty:bool=sqlx::query_scalar("WITH owned AS (SELECT s.* FROM memory_local_sources s JOIN memory_item_erasure_fences f ON f.binding_id=s.binding_id AND (f.lineage_id=s.lineage OR f.source_incarnation=s.incarnation) WHERE f.binding_id=$1 AND f.job_id=$2) SELECT EXISTS(SELECT 1 FROM owned WHERE NOT erased OR path IS NOT NULL OR fingerprint IS NOT NULL OR item_id IS NOT NULL) OR EXISTS(SELECT 1 FROM memory_local_receipts r JOIN owned o ON o.id=r.source_id WHERE r.request_mac IS NOT NULL OR r.item_id IS NOT NULL OR r.request_key NOT LIKE 'erased:%') OR EXISTS(SELECT 1 FROM memory_local_admissions a JOIN owned o ON o.id=a.source_id WHERE NOT a.revoked OR a.observation<>'{}')")
            .bind(s.binding_id).bind(job).fetch_one(&mut *a.tx).await?;
        a.commit().await?;
        Ok(!dirty && self.store.verify_absent(s, f, job).await?)
    }
}
fn page(rows: Vec<(Uuid, Value)>) -> Value {
    let next = if rows.len() > 100 {
        rows.get(99).map(|r| r.0)
    } else {
        None
    };
    json!({"family":FAMILY,"version":VERSION,"items":rows.into_iter().take(100).map(|r|r.1).collect::<Vec<_>>(),"next_after":next})
}
