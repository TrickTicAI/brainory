//! D6/D7 copy ownership. D1 owns immutable definitions and the deletion ledger;
//! these leaves export evidence and reapply that ledger after a restore.
use crate::memory::{
    domain::Record,
    jobs::{
        self,
        family::{Family, Registry},
    },
    store::items::{Error, ItemStore},
};
use memory_protocol::{
    memory::{ActorKind, Fence, Scope},
    Uuid,
};
use serde_json::{json, Value};
use std::sync::Arc;
mod metrix;
mod metrix_quality;
mod metrix_standalone;

#[derive(Clone)]
pub struct Evidence {
    store: ItemStore,
    operational: bool,
}
impl Evidence {
    pub const FAMILIES: [&'static str; 2] = ["D6.operational", "D7.quality"];
    pub fn new(store: ItemStore, operational: bool) -> Self {
        Self { store, operational }
    }
    pub fn register(store: ItemStore, registry: &mut Registry) -> jobs::Result<()> {
        for operational in [true, false] {
            let leaf = Self::new(store.clone(), operational);
            registry.register(leaf.name(), Arc::new(leaf))?;
        }
        Ok(())
    }
    fn name(&self) -> &'static str {
        Self::FAMILIES[usize::from(!self.operational)]
    }
    pub async fn enumerate(
        &self,
        s: &Scope,
        f: &Fence,
        after: Option<Uuid>,
    ) -> jobs::Result<Value> {
        let page = self.export_page(s, f, after).await?;
        Ok(
            json!({"family":self.name(),"schema_version":1,"owner":"EX-02","snapshot_revision":page["snapshot_revision"],"selectors":page["rows"].as_array().ok_or(jobs::Error::Invalid)?.iter().map(|r|json!({"id":r["id"],"kind":r["kind"],"revision":r["revision"]})).collect::<Vec<_>>(),"next_cursor":page["next_cursor"],"definition_family":"D1.items_versions_sources","backup":"full_private_pg_dump","external_exclusions":["original_host_files","original_skills","original_workflows"]}),
        )
    }
    pub async fn apply_restore_ledger(&self, s: &Scope, f: &Fence, head: i64) -> jobs::Result<()> {
        if head != f.deletion_watermark {
            return Err(jobs::Error::Conflict);
        }
        let mut a = self.store.access(s, f, "memory.erase", false).await?;
        let jobs:Vec<Uuid>=sqlx::query_scalar("SELECT DISTINCT job_id FROM memory_item_erasure_fences WHERE tenant_id=$1 AND binding_id=$2 AND ledger_seq<=$3 ORDER BY job_id LIMIT 1001")
            .bind(s.tenant_id).bind(s.binding_id).bind(head).fetch_all(&mut *a.tx).await?;
        if jobs.len() > 1000 {
            return Err(jobs::Error::Backpressure);
        }
        a.commit().await?;
        for job in jobs {
            let mut done = false;
            for _ in 0..1000 {
                if self.erase_batch(s, f, job).await? {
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
impl Family for Evidence {
    async fn export_page(&self, s: &Scope, f: &Fence, after: Option<Uuid>) -> jobs::Result<Value> {
        if s.actor_kind != ActorKind::Owner {
            return Err(jobs::Error::Denied);
        }
        let mut a = self.store.access(s, f, "memory.export", false).await?;
        let rows: Vec<(Uuid, Value)> = sqlx::query_as(if self.operational {
            include_str!("operational.sql")
        } else {
            include_str!("quality.sql")
        })
        .bind(s.binding_id)
        .bind(after)
        .fetch_all(&mut *a.tx)
        .await?;
        let more = rows.len() > 50;
        let mut last = None;
        let mut values = vec![];
        for (id, mut row) in rows.into_iter().take(50) {
            last = Some(id);
            let mut admitted = true;
            if let Some(ceiling) = row["ceiling"].as_array() {
                admitted &= ceiling.iter().all(|v| {
                    v.as_str()
                        .is_some_and(|v| s.sensitivities.iter().any(|x| x == v))
                });
            }
            for id in row["item_ids"].as_array().into_iter().flatten() {
                let id = id.as_str().ok_or(jobs::Error::Invalid)?;
                match a.authorize_evidence_source(id).await {
                    Ok(()) => {}
                    Err(Error::NotFound | Error::Denied) => admitted = false,
                    Err(e) => return Err(e.into()),
                }
            }
            for record in row["records"].as_array().into_iter().flatten() {
                match serde_json::from_value::<Record>(record.clone()) {
                    Ok(record) => admitted &= a.authorize_record(&record).is_ok(),
                    Err(_) => admitted = false,
                }
            }
            row.as_object_mut()
                .ok_or(jobs::Error::Invalid)?
                .remove("records");
            row["export_id"] = json!(id);
            if !admitted {
                row["payload"] = Value::Null;
                row["unavailable_reason"] = json!("source_or_sensitivity_unavailable");
            }
            values.push(row);
        }
        let snapshot = a.snapshot;
        a.commit().await?;
        Ok(
            json!({"family":self.name(),"schema_version":1,"snapshot_revision":snapshot,"rows":values,"next_cursor":if more{last}else{None}}),
        )
    }
    async fn export_effects(
        &self,
        s: &Scope,
        f: &Fence,
        _job: Uuid,
        after: i64,
    ) -> jobs::Result<Value> {
        if after != 0 {
            return Err(jobs::Error::Invalid);
        }
        self.store
            .access(s, f, "memory.export", false)
            .await?
            .commit()
            .await?;
        Ok(
            json!({"family":self.name(),"rows":[],"included_in":"export_page","next_checkpoint":null}),
        )
    }
    async fn export_events(
        &self,
        s: &Scope,
        f: &Fence,
        after: Option<Uuid>,
    ) -> jobs::Result<Value> {
        self.export_page(s, f, after).await
    }
    async fn erase_batch(&self, s: &Scope, f: &Fence, job: Uuid) -> jobs::Result<bool> {
        let mut a = self.store.access(s, f, "memory.erase", true).await?;
        let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1 AND binding_id=$2 AND job_id=$3)")
            .bind(s.tenant_id).bind(s.binding_id).bind(job).fetch_one(&mut *a.tx).await?;
        if !exists {
            return Err(jobs::Error::Denied);
        }
        let complete: bool = sqlx::query_scalar("SELECT memory_mem02_erase_batch($1,$2,$3)")
            .bind(s.tenant_id)
            .bind(s.binding_id)
            .bind(job)
            .fetch_one(&mut *a.tx)
            .await?;
        let legacy_complete = if self.operational {
            true
        } else {
            let feedback = metrix::erase(&mut a, job).await?;
            let quality = metrix_quality::erase(&mut a, job).await?;
            feedback && quality
        };
        let standalone_complete = metrix_standalone::erase(&mut a, job).await?;
        a.commit().await?;
        Ok(complete && legacy_complete && standalone_complete)
    }
    async fn verify_absent(&self, s: &Scope, f: &Fence, job: Uuid) -> jobs::Result<bool> {
        let mut a = self.store.access(s, f, "memory.erase", false).await?;
        let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE tenant_id=$1 AND binding_id=$2 AND job_id=$3) AND NOT EXISTS(SELECT 1 FROM memory_mem02_erasure_pending WHERE tenant_id=$1 AND binding_id=$2 AND job_id=$3)")
            .bind(s.tenant_id).bind(s.binding_id).bind(job).fetch_one(&mut *a.tx).await?;
        let legacy_absent = self.operational
            || (metrix::absent(&mut a, job).await? && metrix_quality::absent(&mut a, job).await?);
        let standalone_absent = metrix_standalone::absent(&mut a, job).await?;
        a.commit().await?;
        Ok(valid && legacy_absent && standalone_absent)
    }
}
