//! Renewal uses an existing admission from the same capture source. It never
//! fabricates authority or changes the historical handoff/admission record.
use super::*;
use crate::memory::jobs;
impl Feedback {
    pub(in crate::memory) async fn renew_group(
        &self,
        scope: &Scope,
        fence: &Fence,
    ) -> jobs::Result<()> {
        let rows: Vec<(Uuid,Uuid,String,Uuid)> = sqlx::query_as("SELECT q.handoff_id,q.receipt_id,q.item_id,h.source_id FROM memory_feedback_judge_queue q JOIN memory_capture_handoffs h ON h.id=q.handoff_id JOIN memory_capture_admissions ca ON ca.id=coalesce(q.renewed_admission_id,h.admission_id) WHERE q.state='pending' AND ca.scope=$1 AND ca.fence=$2 ORDER BY q.created_at,q.receipt_id,q.item_id LIMIT 50")
            .bind(json!(scope)).bind(json!(fence)).fetch_all(self.store.context().pool()).await?;
        for (handoff, receipt, item, source) in rows {
            let candidates: Vec<(Uuid,Value,Value)> = sqlx::query_as("SELECT ca.id,ca.scope,ca.fence FROM memory_capture_admissions ca JOIN memory_capture_sources s ON s.id=ca.source_id JOIN memory_item_store_state st ON st.binding_id=s.binding_id JOIN memory_facade_grants g ON g.binding_id=s.binding_id AND g.actor_id=s.actor_id WHERE ca.source_id=$1 AND (ca.scope->>'grant_revision')::bigint=g.revision AND ca.fence=jsonb_build_object('policy_epochs',st.policy_epochs,'permission_revision',st.permission_revision,'deletion_watermark',st.deletion_watermark,'mode',st.mode,'paused',st.paused) AND NOT ca.revoked AND ca.expires_at>clock_timestamp() AND ca.scope<>'{}' AND NOT s.erased AND NOT s.internal AND NOT s.excluded AND NOT EXISTS(SELECT 1 FROM memory_capture_sources other WHERE other.binding_id=s.binding_id AND other.session_id=s.session_id AND (other.erased OR other.excluded OR other.internal)) ORDER BY ca.expires_at DESC,ca.id LIMIT 4")
                .bind(source).fetch_all(self.store.context().pool()).await?;
            let mut renewed = false;
            for (id, s, f) in candidates {
                let s: Scope = serde_json::from_value(s)?;
                let f: Fence = serde_json::from_value(f)?;
                if s.binding_id != scope.binding_id
                    || s.actor_id != scope.actor_id
                    || s.tenant_id != scope.tenant_id
                    || (&s == scope && &f == fence)
                {
                    continue;
                }
                let mut a = match self.store.access(&s, &f, "remember", true).await {
                    Ok(a) if a.learning().is_ok() => a,
                    Ok(_) | Err(Error::Denied | Error::Conflict | Error::NotFound) => continue,
                    Err(e) => return Err(e.into()),
                };
                sqlx::query("UPDATE memory_feedback_judge_queue SET renewed_admission_id=$4,renewals=renewals+1,request_key=NULL,dispatch_at=clock_timestamp() WHERE handoff_id=$1 AND receipt_id=$2 AND item_id=$3 AND state='pending'")
                    .bind(handoff).bind(receipt).bind(&item).bind(id).execute(&mut *a.tx).await?;
                a.commit().await?;
                renewed = true;
                break;
            }
            if !renewed {
                // A fresh source admission may arrive later. Retain pending work
                // until normal expiry/revocation cleanup; never fabricate a grant.
                sqlx::query("UPDATE memory_feedback_judge_queue SET available_at=clock_timestamp()+interval '5 minutes',dispatch_at=clock_timestamp() WHERE handoff_id=$1 AND receipt_id=$2 AND item_id=$3 AND state='pending'")
                    .bind(handoff).bind(receipt).bind(item).execute(self.store.context().pool()).await?;
            }
        }
        Ok(())
    }
}
