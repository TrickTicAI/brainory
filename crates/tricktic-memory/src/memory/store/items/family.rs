//! Concrete D1 adapter hooks. EX-CORE-12 supplies shared trait registration;
//! EX-CORE-28 composes family closure, independent ledger and recovery barriers.
use super::*;
use hmac::{Hmac, Mac};
use sha2::Sha256;

pub const REGISTRATION: FamilyRegistration = FamilyRegistration {
    family: "D1.items_versions_sources",
    schema_version: 1,
    owner: "EX-CORE-09",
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
        "version.payload",
        "source.payload",
        "preview.payload",
        "receipt.request_mac",
    ],
    evidence: "memory::store::items::tests",
};
#[derive(Debug, Serialize)]
pub struct FamilyRegistration {
    pub family: &'static str,
    pub schema_version: u32,
    pub owner: &'static str,
    pub hooks: &'static [&'static str],
    pub copies: &'static [&'static str],
    pub evidence: &'static str,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Selector {
    Item {
        id: String,
    },
    Source {
        incarnation_id: Uuid,
    },
    /// EX-63: an owner's reviewed data erase, fenced in bounded chunks. Every
    /// lineage must already belong to this binding.
    Lineages {
        lineage_ids: Vec<Uuid>,
    },
}
#[derive(Debug, Serialize, Deserialize)]
pub struct ErasureReceipt {
    pub job_id: Uuid,
    pub ledger_seq: i64,
    pub lineages: i64,
    pub active_complete: bool,
}

impl Access {
    pub(in crate::memory) async fn closure(&mut self, selector: &Selector) -> Result<Vec<Uuid>> {
        let initial=match selector{
            Selector::Item{id}=>vec![self.stored(id).await?.lineage_id],
            Selector::Source{incarnation_id}=>sqlx::query_scalar("SELECT DISTINCT v.lineage_id FROM memory_item_sources s JOIN memory_item_versions v ON v.tenant_id=s.tenant_id AND v.id=s.item_id WHERE s.tenant_id=$1 AND s.incarnation_id=$2")
                .bind(self.scope.tenant_id).bind(incarnation_id).fetch_all(&mut *self.tx).await?,
            Selector::Lineages{lineage_ids}=>{
                if lineage_ids.is_empty() || lineage_ids.len() > 200 {
                    return Err(Error::Invalid);
                }
                let found:Vec<Uuid>=sqlx::query_scalar("SELECT DISTINCT lineage_id FROM memory_item_versions WHERE tenant_id=$1 AND binding_id=$2 AND lineage_id=ANY($3)")
                    .bind(self.scope.tenant_id).bind(self.scope.binding_id).bind(lineage_ids).fetch_all(&mut *self.tx).await?;
                let mut wanted = lineage_ids.clone();
                wanted.sort();
                wanted.dedup();
                if found.len() != wanted.len() {
                    return Err(Error::NotFound);
                }
                found
            }
        };
        if initial.is_empty() {
            return Err(Error::NotFound);
        }
        let all:Vec<Uuid>=sqlx::query_scalar("WITH RECURSIVE closure(id) AS (SELECT unnest($2::uuid[]) UNION SELECT d.child FROM memory_item_derivations d JOIN closure c ON c.id=d.parent WHERE d.tenant_id=$1) SELECT id FROM closure ORDER BY id LIMIT 1001")
            .bind(self.scope.tenant_id).bind(&initial).fetch_all(&mut *self.tx).await?;
        if all.len() > 1000 {
            return Err(Error::Incomplete);
        }
        // A leaf cannot accept partial closure across another binding/permission.
        let inaccessible:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_versions WHERE tenant_id=$1 AND lineage_id=ANY($2) AND (binding_id<>$3 OR NOT sensitivity=ANY($4)))")
            .bind(self.scope.tenant_id).bind(&all).bind(self.scope.binding_id).bind(&self.scope.sensitivities).fetch_one(&mut *self.tx).await?;
        if inaccessible {
            return Err(Error::Incomplete);
        }
        Ok(all)
    }
}
impl ItemStore {
    pub async fn preview_erasure(
        &self,
        scope: &Scope,
        fence: &Fence,
        selector: Selector,
    ) -> Result<Preview> {
        let mut a = self.access(scope, fence, "memory.erase", true).await?;
        let lineages = a.closure(&selector).await?;
        let preview = a
            .preview(
                "erasure",
                serde_json::json!({"selector":selector,"lineages":lineages}),
            )
            .await?;
        a.commit().await?;
        Ok(preview)
    }
    /// The caller supplies the orchestrator's durable ledger identity. This D1
    /// transaction accepts no new reads after commit and never claims other
    /// families/backups/providers complete. The fixture ledger is local only.
    pub async fn fence(
        &self,
        scope: &Scope,
        fence: &Fence,
        selector: Selector,
        confirmation: Confirmation,
        job: Uuid,
        ledger_seq: i64,
    ) -> Result<ErasureReceipt> {
        let mut a = self.access(scope, fence, "memory.erase", true).await?;
        let result = a
            .fence_erasure(selector, confirmation, job, ledger_seq)
            .await?;
        a.commit().await?;
        Ok(result)
    }
    /// Idempotent bounded batch: remaining rows are the durable checkpoint.
    /// Caller retries the same job until this family verifies absent.
    pub async fn erase_batch(
        &self,
        scope: &Scope,
        fence: &Fence,
        job: Uuid,
        limit: i64,
    ) -> Result<ErasureReceipt> {
        if !(1..=200).contains(&limit) {
            return Err(Error::Invalid);
        }
        let mut a = self.access(scope, fence, "memory.erase", true).await?;
        let (seq,count):(Option<i64>,i64)=sqlx::query_as("SELECT max(ledger_seq),count(*) FROM memory_item_erasure_fences WHERE tenant_id=$1 AND binding_id=$2 AND job_id=$3")
            .bind(scope.tenant_id).bind(scope.binding_id).bind(job).fetch_one(&mut *a.tx).await?;
        let seq = seq.ok_or(Error::NotFound)?;
        let ids:Vec<String>=sqlx::query_scalar("SELECT v.id FROM memory_item_versions v JOIN memory_item_erasure_fences f ON f.tenant_id=v.tenant_id AND f.lineage_id=v.lineage_id WHERE f.tenant_id=$1 AND f.binding_id=$2 AND f.job_id=$3 AND v.payload IS NOT NULL ORDER BY v.id LIMIT $4")
            .bind(scope.tenant_id).bind(scope.binding_id).bind(job).bind(limit).fetch_all(&mut *a.tx).await?;
        sqlx::query(
            "UPDATE memory_item_sources SET payload=NULL WHERE tenant_id=$1 AND item_id=ANY($2)",
        )
        .bind(scope.tenant_id)
        .bind(&ids)
        .execute(&mut *a.tx)
        .await?;
        sqlx::query("UPDATE memory_item_versions SET payload=NULL,entity_id=NULL,attribute_key=NULL WHERE tenant_id=$1 AND id=ANY($2)").bind(scope.tenant_id).bind(&ids).execute(&mut *a.tx).await?;
        sqlx::query("UPDATE memory_item_receipts r SET request_mac=NULL,result_id=NULL FROM memory_item_erasure_fences f WHERE r.binding_id=f.binding_id AND r.lineage_id=f.lineage_id AND f.job_id=$1 AND f.binding_id=$2")
            .bind(job).bind(scope.binding_id).execute(&mut *a.tx).await?;
        let absent = verify(&mut a, job).await?;
        a.commit().await?;
        Ok(ErasureReceipt {
            job_id: job,
            ledger_seq: seq,
            lineages: count,
            active_complete: absent,
        })
    }
    pub async fn verify_absent(&self, scope: &Scope, fence: &Fence, job: Uuid) -> Result<bool> {
        let mut a = self.access(scope, fence, "memory.erase", true).await?;
        let absent = verify(&mut a, job).await?;
        a.commit().await?;
        Ok(absent)
    }
    /// This is a *consumer* of the external restore ledger, not a replacement
    /// for it. A missing/newer trusted head cannot be acknowledged as restored.
    pub async fn apply_restore_ledger(
        &self,
        scope: &Scope,
        fence: &Fence,
        trusted_head: Option<i64>,
    ) -> Result<()> {
        let mut a = self.access(scope, fence, "memory.erase", true).await?;
        sqlx::query("UPDATE memory_item_store_state SET restore_ready=false WHERE binding_id=$1")
            .bind(scope.binding_id)
            .execute(&mut *a.tx)
            .await?;
        if trusted_head != Some(a.fence.deletion_watermark) {
            a.commit().await?;
            return Err(Error::Incomplete);
        }
        let jobs: Vec<Uuid> = sqlx::query_scalar(
            "SELECT DISTINCT job_id FROM memory_item_erasure_fences WHERE binding_id=$1",
        )
        .bind(scope.binding_id)
        .fetch_all(&mut *a.tx)
        .await?;
        for job in jobs {
            if !verify(&mut a, job).await? {
                a.commit().await?;
                return Err(Error::Incomplete);
            }
        }
        sqlx::query("UPDATE memory_item_store_state SET restore_ready=true WHERE binding_id=$1")
            .bind(scope.binding_id)
            .execute(&mut *a.tx)
            .await?;
        a.commit().await?;
        Ok(())
    }
}
pub(in crate::memory) async fn verify(a: &mut Access, job: Uuid) -> Result<bool> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE binding_id=$1 AND job_id=$2)",
    )
    .bind(a.scope.binding_id)
    .bind(job)
    .fetch_one(&mut *a.tx)
    .await?;
    if !exists {
        return Err(Error::NotFound);
    }
    let dirty:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences f JOIN memory_item_versions v ON v.tenant_id=f.tenant_id AND v.lineage_id=f.lineage_id LEFT JOIN memory_item_sources s ON s.tenant_id=v.tenant_id AND s.item_id=v.id WHERE f.binding_id=$1 AND f.job_id=$2 AND (v.payload IS NOT NULL OR s.payload IS NOT NULL)) OR EXISTS(SELECT 1 FROM memory_item_receipts r JOIN memory_item_erasure_fences f ON r.binding_id=f.binding_id AND r.lineage_id=f.lineage_id WHERE f.binding_id=$1 AND f.job_id=$2 AND (r.request_mac IS NOT NULL OR r.result_id IS NOT NULL))")
        .bind(a.scope.binding_id).bind(job).fetch_one(&mut *a.tx).await?;
    Ok(!dirty)
}

impl Access {
    /// Shared atomic D1 fence transaction; callers add dependent receipts before
    /// committing this same authenticated access transaction.
    pub(in crate::memory) async fn fence_erasure(
        &mut self,
        selector: Selector,
        confirmation: Confirmation,
        job: Uuid,
        ledger_seq: i64,
    ) -> Result<ErasureReceipt> {
        let scope = self.scope.clone();
        let fence = self.fence.clone();
        let a = self;
        let mut mac =
            Hmac::<Sha256>::new_from_slice(a.secret.as_bytes()).map_err(|_| Error::Invalid)?;
        mac.update(&serde_json::to_vec(&selector)?);
        let selector_mac = hex::encode(mac.finalize().into_bytes());
        let previous:Option<(Uuid,i64,Uuid,Uuid,String,i64)>=sqlx::query_as("SELECT actor_id,ledger_seq,preview_id,digest,selector_mac,lineage_count FROM memory_item_erasure_jobs WHERE binding_id=$1 AND job_id=$2")
            .bind(scope.binding_id).bind(job).fetch_optional(&mut *a.tx).await?;
        if let Some((actor, seq, preview, digest, saved, count)) = previous {
            if actor != scope.actor_id
                || seq != ledger_seq
                || preview != confirmation.preview_id
                || digest != confirmation.digest
                || saved != selector_mac
            {
                return Err(Error::Conflict);
            }
            let active_complete = verify(a, job).await?;
            return Ok(ErasureReceipt {
                job_id: job,
                ledger_seq: seq,
                lineages: count,
                active_complete,
            });
        }
        if ledger_seq <= fence.deletion_watermark {
            return Err(Error::Conflict);
        }
        let lineages = a.closure(&selector).await?;
        a.confirm(
            "erasure",
            &confirmation,
            &serde_json::json!({"selector":selector,"lineages":lineages}),
        )
        .await?;
        let source = match selector {
            Selector::Source { incarnation_id } => Some(incarnation_id),
            _ => None,
        };
        for id in &lineages {
            sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id,source_incarnation) VALUES($1,$2,$3,$4,$5,$6)")
                .bind(scope.tenant_id).bind(scope.binding_id).bind(job).bind(ledger_seq).bind(id).bind(source).execute(&mut *a.tx).await?;
        }
        sqlx::query("UPDATE memory_item_store_state SET deletion_watermark=$2 WHERE binding_id=$1")
            .bind(scope.binding_id)
            .bind(ledger_seq)
            .execute(&mut *a.tx)
            .await?;
        sqlx::query("INSERT INTO memory_item_erasure_jobs(binding_id,job_id,actor_id,ledger_seq,preview_id,digest,selector_mac,lineage_count) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
            .bind(scope.binding_id).bind(job).bind(scope.actor_id).bind(ledger_seq).bind(confirmation.preview_id).bind(confirmation.digest).bind(selector_mac).bind(lineages.len() as i64).execute(&mut *a.tx).await?;
        // Selector/draft copies may include erased text; remove all stale binding
        // previews in the same fence transaction, not after asynchronous cleanup.
        sqlx::query("DELETE FROM memory_item_previews WHERE binding_id=$1")
            .bind(scope.binding_id)
            .execute(&mut *a.tx)
            .await?;
        a.advance().await?;
        Ok(ErasureReceipt {
            job_id: job,
            ledger_seq,
            lineages: lineages.len() as i64,
            active_complete: false,
        })
    }
}
