//! A blinded, stratified owner check of immutable delivered memory revisions.
//! No machine verdict is displayed before the owner grades; labels stay separate.
use super::*;
use memory_protocol::memory::ActorKind;

impl Quality {
    pub async fn grader_samples(&self, s: &Scope, f: &Fence) -> Result<Value> {
        if s.actor_kind != ActorKind::Owner {
            return Err(Error::Denied);
        }
        let mut a = self
            .retrieval
            .store
            .access(s, f, "memory.inspect", false)
            .await?;
        let rows: Vec<Value> = sqlx::query_scalar(include_str!("grader_samples.sql"))
            .bind(s.binding_id)
            .bind(&s.sensitivities)
            .fetch_all(&mut *a.tx)
            .await?;
        let mut cases = Vec::new();
        for row in rows {
            let record: Record = serde_json::from_value(row["memory"].clone())?;
            if a.authorize_record(&record).is_err() {
                continue;
            }
            a.authorize_evidence_source(&record.id).await?;
            let sample = json!({"id":row["id"],"query":row["query"],
                "memory":format!("{}\n{}\n{}",record.title,record.summary,record.content),
                "outcome":row["outcome"]["summary"],"owner_verdict":row["owner_verdict"]});
            // Do not redact away evidence and then invite a confident verdict.
            // Entire secret-bearing/oversized cases are omitted from this view.
            let encoded = serde_json::to_string(&sample)?;
            if encoded.len() > 16000 || crate::memory::domain::raw_secret_signal(&encoded).is_some()
            {
                continue;
            }
            cases.push(sample);
            if cases.len() == 20 {
                break;
            }
        }
        a.commit().await?;
        Ok(json!({"contract":"memory.grader-audit/v1","cases":cases,
            "sampling":"Up to 20 cases in this project, balanced across original positive, negative and mixed judgments. Secret-bearing cases are omitted. Outcomes are partial summaries; choose cannot tell when evidence is insufficient."}))
    }

    pub async fn grade_sample(
        &self,
        s: &Scope,
        f: &Fence,
        key: &str,
        id: Uuid,
        verdict: &str,
    ) -> Result<Value> {
        if s.actor_kind != ActorKind::Owner {
            return Err(Error::Denied);
        }
        if !["positive", "negative", "mixed", "unknown"].contains(&verdict) {
            return Err(Error::Invalid);
        }
        let mut a = self
            .retrieval
            .store
            .access(s, f, "memory.manage_cases", true)
            .await?;
        let digest =
            a.request_mac(&json!({"operation":"grade_sample","id":id,"verdict":verdict}))?;
        if let Some(saved) = a.replay_effect(key, &digest).await? {
            a.commit().await?;
            return Ok(saved);
        }
        let item: String = sqlx::query_scalar("SELECT f.item_id FROM memory_feedback_eligible f JOIN memory_retrieval_receipts r ON r.id=f.receipt_id WHERE f.id=$1 AND f.binding_id=$2 AND f.source='judged.v1' AND r.hook")
            .bind(id).bind(s.binding_id).fetch_optional(&mut *a.tx).await?.ok_or(Error::NotFound)?;
        a.authorize_evidence_source(&item).await?;
        let review = Uuid::new_v4();
        sqlx::query("INSERT INTO memory_grader_reviews(id,feedback_id,binding_id,actor_id,verdict) VALUES($1,$2,$3,$4,$5)")
            .bind(review).bind(id).bind(s.binding_id).bind(s.actor_id).bind(verdict).execute(&mut *a.tx).await?;
        let reply =
            json!({"id":review,"feedback_id":id,"verdict":verdict,"calibration_changed":false});
        let reply = a.save_effect(key, &digest, vec![item], reply).await?;
        a.commit().await?;
        Ok(reply)
    }
}
