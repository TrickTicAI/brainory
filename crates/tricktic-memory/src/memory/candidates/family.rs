//! D1 candidate/review and D2 approval copies. Future family orchestration must
//! combine these hooks with the item family and independently replicated ledger.
use super::*;
use crate::memory::store::items::{Confirmation, Preview};
pub const REGISTRATION: crate::memory::store::items::family::FamilyRegistration =
    crate::memory::store::items::family::FamilyRegistration {
        family: "D2.candidates_reviews_approvals",
        schema_version: 1,
        owner: "EX-CORE-10",
        hooks: &[
            "export_write_page",
            "preview_candidate_erasure",
            "fence_candidate",
            "verify_write_absent",
        ],
        copies: &[
            "candidate.payload",
            "review.payload",
            "approval.payload",
            "approval.digest",
            "receipt.payload",
            "receipt.request_mac",
            "admission.sources",
            "item.source.memory_review",
        ],
        evidence: "memory::candidates::tests",
    };
impl ItemStore {
    pub async fn export_write_page(
        &self,
        scope: &Scope,
        fence: &Fence,
        snapshot: i64,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Value> {
        if !(1..=50).contains(&limit) {
            return Err(Error::Invalid);
        }
        let mut a = self.access(scope, fence, "memory.export", false).await?;
        if snapshot != a.snapshot {
            return Err(Error::Expired);
        }
        let rows:Vec<(String,Option<Value>,String)>=sqlx::query_as("SELECT id,payload,status FROM memory_write_candidates WHERE binding_id=$1 AND sensitivity=ANY($2) AND ($3::text IS NULL OR id>$3) ORDER BY id LIMIT $4")
   .bind(scope.binding_id).bind(&scope.sensitivities).bind(after).bind(limit+1).fetch_all(&mut *a.tx).await?;
        let more = rows.len() > limit as usize;
        let mut output = vec![];
        let mut last = None;
        for (id, payload, status) in rows.into_iter().take(limit as usize) {
            last = Some(id.clone());
            let reviews:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',id,'actor_id',actor_id,'action',action,'payload',payload,'created_at',created_at) FROM memory_write_reviews WHERE candidate_id=$1 ORDER BY id LIMIT 201").bind(&id).fetch_all(&mut *a.tx).await?;
            let approvals:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',id,'actor_id',actor_id,'state',state,'revision',revision,'candidate_ids',candidate_ids,'digest',digest,'payload',payload,'expires_at',expires_at,'reviewer_id',reviewer_id,'scope',scope,'fence',fence,'credential_id',credential_id,'grant_revision',grant_revision) FROM memory_write_approvals WHERE binding_id=$1 AND $2=ANY(candidate_ids) ORDER BY id LIMIT 201").bind(scope.binding_id).bind(&id).fetch_all(&mut *a.tx).await?;
            if reviews.len() > 200 || approvals.len() > 200 {
                return Err(Error::Incomplete);
            }
            for approval in &approvals {
                for other in approval["candidate_ids"].as_array().ok_or(Error::Invalid)? {
                    let other = other.as_str().ok_or(Error::Invalid)?;
                    let allowed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_write_candidates WHERE id=$1 AND binding_id=$2 AND sensitivity=ANY($3))").bind(other).bind(scope.binding_id).bind(&scope.sensitivities).fetch_one(&mut *a.tx).await?;
                    if !allowed {
                        return Err(Error::Incomplete);
                    }
                }
            }
            let receipts:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('actor_id',actor_id,'authority_epoch',authority_epoch,'idempotency_key',idempotency_key,'receipt_id',receipt_id,'request_mac',request_mac,'candidate_ids',candidate_ids,'payload',payload) FROM memory_write_receipts WHERE binding_id=$1 AND $2=ANY(candidate_ids) ORDER BY receipt_id LIMIT 201").bind(scope.binding_id).bind(&id).fetch_all(&mut *a.tx).await?;
            if receipts.len() > 200 {
                return Err(Error::Incomplete);
            }
            for receipt in &receipts {
                for candidate in receipt["candidate_ids"].as_array().ok_or(Error::Invalid)? {
                    let allowed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_write_candidates WHERE id=$1 AND binding_id=$2 AND sensitivity=ANY($3))").bind(candidate.as_str().ok_or(Error::Invalid)?).bind(scope.binding_id).bind(&scope.sensitivities).fetch_one(&mut *a.tx).await?;
                    if !allowed {
                        return Err(Error::Incomplete);
                    }
                }
            }
            output.push(json!({"id":id,"status":status,"payload":payload,"reviews":reviews,"approvals":approvals,"receipts":receipts}));
        }
        a.commit().await?;
        Ok(
            json!({"schema":"ade.memory.writes.fixture.v1","items":output,"snapshot_revision":snapshot,"next_cursor":if more{last}else{None}}),
        )
    }
    pub async fn preview_candidate_erasure(
        &self,
        scope: &Scope,
        fence: &Fence,
        id: &str,
    ) -> Result<Preview> {
        let mut a = self.access(scope, fence, "memory.erase", true).await?;
        let closure = a.candidate_closure(id).await?;
        let preview = a
            .preview("erasure", json!({"candidate_id":id,"lineages":closure}))
            .await?;
        a.commit().await?;
        Ok(preview)
    }
    pub async fn fence_candidate(
        &self,
        scope: &Scope,
        fence: &Fence,
        id: &str,
        confirmation: Confirmation,
        job: Uuid,
        ledger_seq: i64,
    ) -> Result<()> {
        let mut a = self.access(scope, fence, "memory.erase", true).await?;
        let selector_mac = a.request_mac(&json!({"candidate_id":id}))?;
        let previous:Option<(Uuid,i64,Uuid,Uuid,String)>=sqlx::query_as("SELECT actor_id,ledger_seq,preview_id,digest,selector_mac FROM memory_item_erasure_jobs WHERE binding_id=$1 AND job_id=$2")
            .bind(scope.binding_id).bind(job).fetch_optional(&mut *a.tx).await?;
        if let Some((actor, seq, preview, digest, saved)) = previous {
            if actor != scope.actor_id
                || seq != ledger_seq
                || preview != confirmation.preview_id
                || digest != confirmation.digest
                || saved != selector_mac
            {
                return Err(Error::Conflict);
            }
            return a.commit().await;
        }
        if ledger_seq <= fence.deletion_watermark {
            return Err(Error::Conflict);
        }
        let lineages = a.candidate_closure(id).await?;
        a.confirm(
            "erasure",
            &confirmation,
            &json!({"candidate_id":id,"lineages":lineages}),
        )
        .await?;
        for lineage in &lineages {
            sqlx::query("INSERT INTO memory_item_erasure_fences(tenant_id,binding_id,job_id,ledger_seq,lineage_id) VALUES($1,$2,$3,$4,$5)").bind(scope.tenant_id).bind(scope.binding_id).bind(job).bind(ledger_seq).bind(lineage).execute(&mut *a.tx).await?;
        }
        sqlx::query("INSERT INTO memory_item_erasure_jobs(binding_id,job_id,actor_id,ledger_seq,preview_id,digest,selector_mac,lineage_count) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
            .bind(scope.binding_id).bind(job).bind(scope.actor_id).bind(ledger_seq).bind(confirmation.preview_id).bind(confirmation.digest).bind(selector_mac).bind(lineages.len() as i64).execute(&mut *a.tx).await?;
        sqlx::query("UPDATE memory_item_store_state SET deletion_watermark=$2 WHERE binding_id=$1")
            .bind(scope.binding_id)
            .bind(ledger_seq)
            .execute(&mut *a.tx)
            .await?;
        sqlx::query("DELETE FROM memory_item_previews WHERE binding_id=$1")
            .bind(scope.binding_id)
            .execute(&mut *a.tx)
            .await?;
        a.advance().await?;
        a.commit().await
    }
    pub async fn verify_write_absent(
        &self,
        scope: &Scope,
        fence: &Fence,
        job: Uuid,
    ) -> Result<bool> {
        let mut a = self.access(scope, fence, "memory.erase", true).await?;
        let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_erasure_fences WHERE binding_id=$1 AND job_id=$2)").bind(scope.binding_id).bind(job).fetch_one(&mut *a.tx).await?;
        if !exists {
            return Err(Error::NotFound);
        }
        let dirty:bool=sqlx::query_scalar("WITH affected AS (SELECT c.id,c.admission_id,c.payload FROM memory_write_candidates c JOIN memory_item_erasure_fences f ON c.tenant_id=f.tenant_id AND (f.lineage_id=ANY(c.lineages) OR f.source_incarnation=ANY(c.source_incarnations)) WHERE f.binding_id=$1 AND f.job_id=$2) SELECT EXISTS(SELECT 1 FROM affected WHERE payload IS NOT NULL) OR EXISTS(SELECT 1 FROM memory_write_reviews r JOIN affected c ON r.candidate_id=c.id WHERE r.payload IS NOT NULL) OR EXISTS(SELECT 1 FROM memory_write_approvals r JOIN affected c ON c.id=ANY(r.candidate_ids) WHERE r.payload IS NOT NULL OR r.digest IS NOT NULL) OR EXISTS(SELECT 1 FROM memory_write_receipts r JOIN affected c ON c.id=ANY(r.candidate_ids) WHERE r.payload IS NOT NULL OR r.request_mac IS NOT NULL) OR EXISTS(SELECT 1 FROM memory_write_admissions r JOIN affected c ON c.admission_id=r.id WHERE r.sources<>'[]'::jsonb OR r.revoked_at IS NULL)").bind(scope.binding_id).bind(job).fetch_one(&mut *a.tx).await?;
        a.commit().await?;
        Ok(!dirty)
    }
}
impl Access {
    async fn candidate_closure(&mut self, id: &str) -> Result<Vec<Uuid>> {
        let c = self.candidate(id).await?;
        let lineages:Vec<Uuid>=sqlx::query_scalar("WITH RECURSIVE closure(id) AS (SELECT $2::uuid UNION SELECT d.child FROM memory_item_derivations d JOIN closure c ON c.id=d.parent WHERE d.tenant_id=$1) SELECT id FROM closure ORDER BY id LIMIT 1001").bind(self.scope.tenant_id).bind(c.proposal.record.lineage_id).fetch_all(&mut *self.tx).await?;
        if lineages.len() > 1000 {
            return Err(Error::Incomplete);
        }
        let denied:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_item_versions WHERE tenant_id=$1 AND lineage_id=ANY($2) AND (binding_id<>$3 OR NOT sensitivity=ANY($4))) OR EXISTS(SELECT 1 FROM memory_write_candidates WHERE tenant_id=$1 AND lineages && $2 AND (binding_id<>$3 OR NOT sensitivity=ANY($4)))").bind(self.scope.tenant_id).bind(&lineages).bind(self.scope.binding_id).bind(&self.scope.sensitivities).fetch_one(&mut *self.tx).await?;
        if denied {
            return Err(Error::Incomplete);
        }
        Ok(lineages)
    }
}
