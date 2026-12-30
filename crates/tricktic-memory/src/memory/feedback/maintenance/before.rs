//! The daily check as it was before EX-311, unchanged but for its names. Tests
//! compare its decisions and its time with the current one.
use super::*;
use crate::memory::{
    domain::{self, Version},
    store::items::{formatted, VISIBLE},
};
use time::OffsetDateTime;
impl Feedback {
    /// Bounded, idempotent maintenance. Never promotes or edits protected truth.
    pub(in crate::memory) async fn maintain_before(&self, s: &Scope, f: &Fence) -> Result<Value> {
        let pending = self.queue_before(s, f).await?;
        let mut stale = 0;
        let mut archived = 0;
        let mut busy = 0;
        for (id, revision) in pending {
            let (observed, archived_item) = match self.item_before(s, f, &id, revision).await {
                Ok(done) => done,
                // EX-309: a worker waits one second for a save. One busy moment
                // in up to 1,000 used to end the whole daily check. This item is
                // now the one checked longest ago, so the next run starts with it.
                Err(Error::Unavailable) if busy < 10 => {
                    busy += 1;
                    continue;
                }
                Err(e) => return Err(e),
            };
            stale += observed;
            archived += archived_item;
        }
        if busy > 0 {
            tracing::warn!(items = busy, "daily check left out items that were busy");
        }
        Ok(json!({"stale_observations":stale,"archived":archived}))
    }

    /// Carry only version references across commits. Oldest checks go first so
    /// even an interrupted pass makes progress on the next scheduled run.
    pub(in crate::memory) async fn queue_before(
        &self,
        s: &Scope,
        f: &Fence,
    ) -> Result<Vec<(String, i64)>> {
        let mut a = self
            .store
            .access(s, f, "memory.manage_content", true)
            .await?;
        a.learning()?;
        let rows = sqlx::query_as(&format!(
            "SELECT id,revision FROM ({VISIBLE} AND v.is_latest AND v.status='active') eligible
             ORDER BY (SELECT max(e.created_at) FROM memory_maintenance_evidence e
                       WHERE e.binding_id=$2 AND e.item_id=eligible.id AND e.action='checked')
             ASC NULLS FIRST,id LIMIT 1000"
        ))
        .bind(s.tenant_id)
        .bind(s.binding_id)
        .bind(&s.sensitivities)
        .fetch_all(&mut *a.tx)
        .await?;
        a.commit().await?;
        Ok(rows)
    }

    /// Each check needs exclusive project access only for this one item.
    /// Re-admit both the principal and the exact visible version under that lock.
    pub(in crate::memory) async fn item_before(
        &self,
        s: &Scope,
        f: &Fence,
        id: &str,
        revision: i64,
    ) -> Result<(u64, u64)> {
        let mut a = self
            .store
            .access(s, f, "memory.manage_content", true)
            .await?;
        a.learning()?;
        let value: Option<Value> = sqlx::query_scalar(&format!(
            "SELECT payload FROM ({VISIBLE} AND v.is_latest AND v.status='active'
             AND v.id=$4 AND v.revision=$5) eligible"
        ))
        .bind(s.tenant_id)
        .bind(s.binding_id)
        .bind(&s.sensitivities)
        .bind(id)
        .bind(revision)
        .fetch_optional(&mut *a.tx)
        .await?;
        let Some(value) = value else {
            a.commit().await?;
            return Ok((0, 0));
        };
        let before: Record = serde_json::from_value(value)?;
        a.authorize_record(&before)?;
        sqlx::query("INSERT INTO memory_maintenance_evidence(id,binding_id,item_id,item_revision,action,evidence) VALUES(gen_random_uuid(),$1,$2,$3,'checked','{}') ON CONFLICT(binding_id,item_id,item_revision,action) DO UPDATE SET created_at=clock_timestamp()")
            .bind(s.binding_id).bind(&before.id).bind(before.revision).execute(&mut *a.tx).await?;
        // Passive demotion requires observed independent negative evidence,
        // three ordinary injections, and an idle 12-hour window.
        let demoted = sqlx::query("INSERT INTO memory_feedback(id,binding_id,tenant_id,receipt_id,item_id,item_revision,source,signal,score,actor_id) SELECT gen_random_uuid(),$1,$2,rr.id,$3,$4,'unused_demotion.v1','negative',-0.35,$5 FROM memory_retrieval_receipts rr WHERE rr.binding_id=$1 AND rr.purpose='recall' AND rr.learning_allowed AND NOT rr.invalidated AND NOT rr.withheld AND rr.created_at<clock_timestamp()-interval '12 hours' AND memory_output_items(rr) @> jsonb_build_array(jsonb_build_object('id',$3::text,'revision',$4::bigint)) AND EXISTS(SELECT 1 FROM memory_feedback_votes WHERE binding_id=$1 AND item_id=$3 AND source IN ('explicit.v1','judged.v1') AND signal='negative') AND NOT EXISTS(SELECT 1 FROM memory_feedback_votes WHERE binding_id=$1 AND item_id=$3 AND signal='positive') AND (SELECT count(*) FROM memory_retrieval_receipts x WHERE x.binding_id=$1 AND x.purpose='recall' AND x.learning_allowed AND NOT x.invalidated AND NOT x.withheld AND x.created_at<clock_timestamp()-interval '12 hours' AND NOT EXISTS(SELECT 1 FROM memory_capture_sources cs WHERE cs.binding_id=x.binding_id AND cs.session_id=x.session_id AND (cs.erased OR cs.excluded OR cs.internal)) AND memory_output_items(x) @> jsonb_build_array(jsonb_build_object('id',$3::text)))>=3 AND NOT EXISTS(SELECT 1 FROM memory_capture_sources cs WHERE cs.binding_id=$1 AND cs.session_id=rr.session_id AND (cs.erased OR cs.excluded OR cs.internal)) ORDER BY rr.created_at DESC LIMIT 1 ON CONFLICT DO NOTHING")
            .bind(s.binding_id).bind(s.tenant_id).bind(&before.id).bind(before.revision).bind(s.actor_id).execute(&mut *a.tx).await?.rows_affected();
        let age = OffsetDateTime::now_utc() - domain::timestamp(&before.recorded_from)?;
        let evidence:Option<(f64,bool)>=sqlx::query_as("SELECT score,authoritative FROM memory_feedback_scores WHERE binding_id=$1 AND item_id=$2")
            .bind(s.binding_id).bind(&before.id).fetch_optional(&mut *a.tx).await?;
        let negatives:i64=sqlx::query_scalar("SELECT count(DISTINCT receipt_id) FROM memory_feedback_votes WHERE binding_id=$1 AND item_id=$2 AND source='judged.v1' AND signal='negative'")
            .bind(s.binding_id).bind(&before.id).fetch_one(&mut *a.tx).await?;
        let (positives,last_recall):(i64,Option<OffsetDateTime>)=sqlx::query_as("SELECT count(*) FILTER(WHERE signal='positive' AND source IN ('judged.v1','explicit.v1')),max(injected_at) FROM memory_feedback_votes WHERE binding_id=$1 AND item_id=$2")
            .bind(s.binding_id).bind(&before.id).fetch_one(&mut *a.tx).await?;
        let latest:Option<OffsetDateTime>=sqlx::query_scalar("SELECT max(rr.created_at) FROM memory_retrieval_receipts rr WHERE binding_id=$1 AND purpose='recall' AND learning_allowed AND NOT invalidated AND NOT withheld AND NOT EXISTS(SELECT 1 FROM memory_capture_sources cs WHERE cs.binding_id=rr.binding_id AND cs.session_id=rr.session_id AND (cs.erased OR cs.excluded OR cs.internal)) AND memory_output_items(rr) @> jsonb_build_array(jsonb_build_object('id',$2::text))")
            .bind(s.binding_id).bind(&before.id).fetch_one(&mut *a.tx).await?;
        let last_use = before
            .extensions
            .get("last_used_at")
            .and_then(Value::as_str)
            .and_then(|v| domain::timestamp(v).ok());
        let unused = [last_recall, latest, last_use]
            .into_iter()
            .flatten()
            .all(|at| OffsetDateTime::now_utc() - at >= time::Duration::days(30))
            && age >= time::Duration::days(30);
        let protected = before.requires_owner() || before.pinned || before.read_only;
        let archive = !protected
            && !matches!(before.kind.as_str(), "pointer" | "procedural")
            && negatives >= crate::memory::quality::criteria::MEMORY_JUDGED_UNHELPFUL_MIN_NEGATIVES
            && positives == 0
            && unused;
        let inserted = if age < time::Duration::days(30) && !archive {
            0
        } else {
            let action = if archive {
                "archive_judged_misses"
            } else {
                "stale"
            };
            sqlx::query("INSERT INTO memory_maintenance_evidence(id,binding_id,item_id,item_revision,action,evidence) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING")
            .bind(Uuid::new_v4()).bind(s.binding_id).bind(&before.id).bind(before.revision).bind(action).bind(json!({"age_days":age.whole_days(),"judged_negatives":negatives,"score":evidence.map(|v|v.0),"protected":protected,"positive_protection":positives,"unused_30d":unused})).execute(&mut *a.tx).await?.rows_affected()
        };
        let archived = archive && inserted > 0;
        if archived {
            let row = a.stored(&before.id).await?;
            let old = a.hydrate(row).await?;
            let mut after = before.clone();
            let now = OffsetDateTime::now_utc()
                .max(domain::timestamp(&before.recorded_from)? + time::Duration::microseconds(1));
            let now = now
                .replace_nanosecond(now.nanosecond() / 1000 * 1000)
                .map_err(|_| Error::Invalid)?;
            after.id = format!("mem_{}", Uuid::new_v4());
            after.revision += 1;
            after.predecessor_id = Some(before.id.clone());
            after.status = "archived".into();
            after.recorded_from = formatted(now);
            after.created_at = after.recorded_from.clone();
            after.metadata["evidence_archive"] =
                json!({"policy":"judged_misses.v1","negatives":negatives});
            domain::policy::validate_edit(&before, &after)?;
            sqlx::query("UPDATE memory_item_versions SET recorded_until=$3,successor_id=$4,is_latest=false WHERE tenant_id=$1 AND id=$2 AND is_latest")
            .bind(s.tenant_id).bind(&before.id).bind(now).bind(&after.id).execute(&mut *a.tx).await?;
            a.insert(&Version {
                record: after,
                sources: old.sources,
                recorded_until: None,
                successor_id: None,
            })
            .await?;
        }
        // A check timestamp alone cannot change recall. Publish every
        // ranking or content change with the item that caused it.
        if inserted > 0 || demoted > 0 {
            a.advance().await?;
        }
        a.commit().await?;
        Ok((inserted, u64::from(archived)))
    }
}
