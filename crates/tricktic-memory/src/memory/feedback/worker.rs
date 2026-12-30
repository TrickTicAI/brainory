//! Usefulness jobs run only through the existing fenced worker/model ports.
use super::*;
use crate::memory::{
    jobs::{
        self,
        registry::{self, Failure, Step},
        Context, Worker,
    },
    ports::Model,
};
use memory_protocol::memory::{
    jobs::{Purpose, Reference, SourceRef, Submission},
    providers::generation::{Mode as GenerationMode, Request},
};
use sqlx::{Postgres, Transaction};
use std::sync::Arc;
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Work {
    handoff: Uuid,
    receipt: Uuid,
    item: String,
    revision: i64,
}
struct Judge {
    feedback: Feedback,
    model: Arc<dyn Model>,
}
impl Feedback {
    /// Model identity comes from each admitted reply, never process configuration.
    /// No default, subprocess, fallback or paid provider is selected here.
    pub fn register_judge(
        &self,
        r: &mut registry::Registry,
        model: Arc<dyn Model>,
    ) -> jobs::Result<()> {
        r.source(
            super::global::FAMILY,
            Arc::new(super::global::GlobalSources {
                cloud: model.cloud(),
            }),
        )?;
        r.register(
            registry::Descriptor {
                kind: "memory.usefulness_judge",
                capability: "remember",
                purpose: registry::PurposeClass::Learning,
            },
            Arc::new(Judge {
                feedback: self.clone(),
                model,
            }),
        )
    }
    /// Called immediately after a final handoff, or by a bounded recovery sweep.
    /// The source's current grant and exact fence are mandatory; the worker's
    /// admission rejects unavailable models/sources and expired scope identities.
    pub async fn submit_pending(
        &self,
        worker: &Worker,
        reference: &Reference,
    ) -> jobs::Result<usize> {
        let s = &reference.scope;
        let mut a = self
            .store
            .access(s, &reference.fence, "remember", false)
            .await?;
        a.learning()?;
        if !super::admit_automatic_grading(&mut a.tx).await? {
            return Ok(0);
        }
        let rows:Vec<(Uuid,Uuid,String,i64,Value,Uuid,Uuid)>=sqlx::query_as("SELECT q.handoff_id,q.receipt_id,q.item_id,q.item_revision,h.observation,src.lineage,src.incarnation FROM memory_feedback_judge_queue q JOIN memory_capture_handoffs h ON h.id=q.handoff_id JOIN memory_capture_sources src ON src.id=h.source_id JOIN memory_capture_admissions ca ON ca.id=coalesce(q.renewed_admission_id,h.admission_id) WHERE q.binding_id=$1 AND src.actor_id=$2 AND ca.scope=$3 AND ca.fence=$4 AND NOT ca.revoked AND ca.expires_at>clock_timestamp() AND q.available_at<=clock_timestamp() AND q.state='pending' AND h.payload IS NOT NULL AND NOT src.erased AND NOT src.internal AND NOT src.excluded AND NOT EXISTS(SELECT 1 FROM memory_capture_sources other WHERE other.binding_id=src.binding_id AND other.session_id=src.session_id AND (other.erased OR other.excluded OR other.internal)) ORDER BY q.created_at,q.receipt_id,q.item_id LIMIT greatest(0,20-(SELECT count(*) FROM memory_feedback_judge_queue active JOIN memory_jobs j ON j.id=active.job_id WHERE active.binding_id=$1 AND active.state='submitted' AND j.state IN ('queued','running')))")
            .bind(s.binding_id).bind(s.actor_id).bind(json!(s)).bind(json!(reference.fence)).fetch_all(&mut *a.tx).await?;
        let mut submissions = Vec::new();
        for (handoff, receipt, item, revision, observation, lineage, incarnation) in rows {
            let binding: Uuid =
                sqlx::query_scalar("SELECT binding_id FROM memory_retrieval_receipts WHERE id=$1")
                    .bind(receipt)
                    .fetch_one(&mut *a.tx)
                    .await?;
            let global = binding != s.binding_id;
            let v = if global {
                match super::global::item(&mut a.tx, s, receipt, &item, revision).await {
                    Ok((_, v)) => v,
                    Err(e @ (Error::Denied | Error::NotFound | Error::Conflict)) => {
                        settle(&mut a, handoff, receipt, &item, store_reason(&e)).await?;
                        continue;
                    }
                    Err(e) => return Err(e.into()),
                }
            } else {
                let row = match a.stored(&item).await {
                    Ok(row) => row,
                    Err(Error::NotFound) => {
                        settle(&mut a, handoff, receipt, &item, "not_found").await?;
                        continue;
                    }
                    Err(e) => return Err(e.into()),
                };
                if row.revision != revision || row.recorded_until.is_some() {
                    settle(&mut a, handoff, receipt, &item, "conflict").await?;
                    continue;
                }
                match a.hydrate(row).await {
                    Ok(v) => v,
                    Err(e @ (Error::Denied | Error::Conflict | Error::NotFound)) => {
                        settle(&mut a, handoff, receipt, &item, store_reason(&e)).await?;
                        continue;
                    }
                    Err(e) => return Err(e.into()),
                }
            };
            let Some(source) = v.sources.first() else {
                settle(&mut a, handoff, receipt, &item, "source_unavailable").await?;
                continue;
            };
            let mut r = reference.clone();
            r.purpose = Purpose::Learning;
            r.workspace_id = observation["workspace_id"]
                .as_str()
                .and_then(|v| v.parse().ok());
            r.observation_id = observation["id"].as_str().and_then(|v| v.parse().ok());
            r.sources = vec![
                SourceRef {
                    family: "capture".into(),
                    id: handoff.to_string(),
                    revision: 1,
                    lineage,
                    incarnation,
                },
                SourceRef {
                    family: if global {
                        super::global::FAMILY
                    } else {
                        "items"
                    }
                    .into(),
                    id: if global {
                        receipt.to_string()
                    } else {
                        item.clone()
                    },
                    revision,
                    lineage: v.record.lineage_id,
                    incarnation: source.incarnation_id,
                },
            ];
            // Stable opaque UUID, persisted before dispatch; retries reuse it.
            let key:Uuid=sqlx::query_scalar("UPDATE memory_feedback_judge_queue SET request_key=coalesce(request_key,gen_random_uuid()) WHERE handoff_id=$1 AND receipt_id=$2 AND item_id=$3 RETURNING request_key")
                .bind(handoff).bind(receipt).bind(&item).fetch_one(&mut *a.tx).await?;
            submissions.push(Submission {
                version: 1,
                kind: "memory.usefulness_judge".into(),
                reference: r,
                idempotency_key: key,
                payload: json!(Work {
                    handoff,
                    receipt,
                    item,
                    revision
                }),
            });
        }
        a.commit().await?;
        let mut submitted = 0;
        for submission in submissions {
            let work: Work = serde_json::from_value(submission.payload.clone())?;
            let receipt = match worker.submit(submission).await {
                Ok(receipt) => receipt,
                Err(jobs::Error::Backpressure) => break,
                Err(jobs::Error::Denied | jobs::Error::Conflict | jobs::Error::NotFound) => {
                    // A policy refresh may race the read/submit boundary. Retry
                    // through the normal source gates; do not settle valid work
                    // merely because this reference became stale mid-dispatch.
                    sqlx::query("UPDATE memory_feedback_judge_queue SET available_at=clock_timestamp()+interval '5 minutes' WHERE handoff_id=$1 AND receipt_id=$2 AND item_id=$3 AND state='pending'")
                        .bind(work.handoff).bind(work.receipt).bind(&work.item).execute(self.store.context().pool()).await?;
                    continue;
                }
                Err(e) => return Err(e),
            };
            let mut a = self
                .store
                .access(s, &reference.fence, "remember", true)
                .await?;
            a.learning()?;
            sqlx::query("UPDATE memory_feedback_judge_queue SET state='submitted',job_id=$4 WHERE handoff_id=$1 AND receipt_id=$2 AND item_id=$3 AND state='pending'")
                .bind(work.handoff).bind(work.receipt).bind(&work.item).bind(receipt.id).execute(&mut *a.tx).await?;
            a.commit().await?;
            submitted += 1;
        }
        Ok(submitted)
    }
}
async fn evidence(
    tx: &mut Transaction<'static, Postgres>,
    r: &Reference,
    w: &Work,
) -> jobs::Result<Value> {
    if r.purpose != Purpose::Learning
        || !r
            .sources
            .iter()
            .any(|s| s.family == "capture" && s.id == w.handoff.to_string())
        || !r.sources.iter().any(|s| {
            (s.family == "items" && s.id == w.item
                || s.family == super::global::FAMILY && s.id == w.receipt.to_string())
                && s.revision == w.revision
        })
    {
        return Err(jobs::Error::Denied);
    }
    let value:Option<Value>=sqlx::query_scalar("SELECT jsonb_build_object('binding_id',rr.binding_id,'memory',v.payload,'run',h.payload->'handoff','injection',jsonb_build_object('id',rr.id,'injected_at',rr.created_at,'delivered',true)) FROM memory_retrieval_receipts rr JOIN memory_capture_sources src ON src.binding_id=$5 AND src.session_id IN (SELECT x.session_id FROM memory_receipt_sessions(rr) x) JOIN memory_capture_handoffs h ON h.source_id=src.id JOIN memory_feedback_judge_queue q ON q.handoff_id=h.id AND q.receipt_id=rr.id AND q.item_id=$3 JOIN memory_capture_admissions ca ON ca.id=coalesce(q.renewed_admission_id,h.admission_id) JOIN memory_item_versions v ON v.binding_id=rr.binding_id AND v.tenant_id=$6 AND v.id=$3 AND v.revision=$4 WHERE rr.id=$1 AND h.id=$2 AND (rr.binding_id=$5 OR EXISTS(SELECT 1 FROM memory_facade_bindings b WHERE b.id=rr.binding_id AND b.account_id=$6 AND b.scope_type='global_user')) AND rr.actor_id=$7 AND src.actor_id=$7 AND q.state IN ('pending','submitted') AND rr.purpose='recall' AND rr.learning_allowed AND NOT rr.withheld AND NOT rr.invalidated AND NOT src.erased AND NOT src.excluded AND NOT src.internal AND NOT EXISTS(SELECT 1 FROM memory_capture_sources other WHERE other.binding_id=src.binding_id AND other.session_id=src.session_id AND (other.erased OR other.excluded OR other.internal)) AND NOT ca.revoked AND ca.expires_at>clock_timestamp() AND ca.fence=$8 AND h.phase='final' AND h.created_at>rr.created_at AND h.payload IS NOT NULL AND v.payload IS NOT NULL AND v.is_latest AND v.status='active' AND v.sensitivity=ANY($9) AND memory_output_items(rr) @> jsonb_build_array(jsonb_build_object('id',v.id,'revision',v.revision))")
        .bind(w.receipt).bind(w.handoff).bind(&w.item).bind(w.revision).bind(r.scope.binding_id).bind(r.scope.tenant_id).bind(r.scope.actor_id).bind(json!(r.fence)).bind(&r.scope.sensitivities).fetch_optional(&mut **tx).await?;
    let mut value = value.ok_or(jobs::Error::Denied)?;
    let binding: Uuid = serde_json::from_value(value["binding_id"].clone())?;
    if binding != r.scope.binding_id {
        super::global::item(tx, &r.scope, w.receipt, &w.item, w.revision).await?;
    }
    // Keep only the claim under review, not unrelated imported metadata,
    // embeddings or provenance blobs that can fail generation's input backstop.
    value["memory"] = compact_memory(&value["memory"]);
    value["run"] = outcome(&value["run"]);
    // Read only admitted spans of this exact actor/source/fence after delivery
    // and no later than this final handoff. Later sessions cannot rewrite a vote.
    let spans: Vec<Value> = sqlx::query_scalar("SELECT h.payload->'handoff' FROM memory_capture_handoffs h JOIN memory_capture_handoffs final ON final.id=$1 JOIN memory_capture_sources src ON src.id=h.source_id JOIN memory_capture_admissions ca ON ca.id=h.admission_id JOIN memory_retrieval_receipts rr ON rr.id=$2 WHERE h.source_id=final.source_id AND h.id<>final.id AND h.created_at>rr.created_at AND h.created_at<=final.created_at AND h.payload IS NOT NULL AND NOT ca.revoked AND ca.fence=$3 AND NOT src.erased AND NOT src.internal AND NOT src.excluded ORDER BY h.created_at DESC,h.id LIMIT 8")
        .bind(w.handoff).bind(w.receipt).bind(json!(r.fence)).fetch_all(&mut **tx).await?;
    let mut retained = Vec::new();
    for span in spans.into_iter().rev() {
        let span = outcome(&span);
        // Leave room for the versioned request envelope within the provider cap.
        let mut candidate = value.clone();
        let mut next = retained.clone();
        next.push(span.clone());
        candidate["post_injection_spans"] = json!(next);
        if serde_json::to_vec(&candidate)?.len() <= 22_000 {
            retained.push(span);
        }
    }
    value["post_injection_spans"] = json!(retained);
    Ok(value)
}
#[async_trait::async_trait]
impl registry::Handler for Judge {
    async fn execute(&self, ctx: &Context, payload: &Value) -> std::result::Result<Step, Failure> {
        let w: Work = serde_json::from_value(payload.clone()).map_err(|_| Failure::Permanent)?;
        let r = ctx.reference();
        let mut a = self
            .feedback
            .store
            .access(&r.scope, &r.fence, "remember", false)
            .await
            .map_err(|_| Failure::Permanent)?;
        let e = evidence(&mut a.tx, r, &w)
            .await
            .map_err(|_| Failure::Permanent)?;
        a.commit().await.map_err(|_| Failure::Permanent)?;
        let input = json!(Request::new(GenerationMode::Usefulness, e.clone()));
        let reply = ctx
            .model(self.model.as_ref(), "memory.usefulness_judge", &input)
            .await?;
        if reply["origin"] != "model" || reply["judged"] != true {
            return Err(Failure::InvalidOutput);
        }
        crate::memory::providers::generation::response(&input, &json!({"output":reply["output"]}))
            .map_err(|_| Failure::InvalidOutput)?;
        crate::memory::providers::generation::validate_identity(&reply["model"])
            .map_err(|_| Failure::InvalidOutput)?;
        let mut identity = reply["model"].clone();
        identity["rubric_sha256"] = json!(crate::memory::providers::generation::rubric_sha256(
            GenerationMode::Usefulness
        ));
        Ok(Step {
            done: true,
            result: json!({"work":w,"evidence":e,"output":reply["output"],"model":identity}),
        })
    }
    async fn commit(
        &self,
        tx: &mut Transaction<'static, Postgres>,
        r: &Reference,
        result: &Value,
    ) -> jobs::Result<()> {
        let w: Work = serde_json::from_value(result["work"].clone())?;
        let e = evidence(tx, r, &w).await?;
        if e != result["evidence"] {
            return Err(jobs::Error::Conflict);
        }
        crate::memory::providers::generation::validate_identity(&result["model"])
            .map_err(|_| jobs::Error::Invalid)?;
        let binding: Uuid = serde_json::from_value(e["binding_id"].clone())?;
        let input = json!(Request::new(GenerationMode::Usefulness, e));
        crate::memory::providers::generation::response(&input, &json!({"output":result["output"]}))
            .map_err(|_| jobs::Error::Invalid)?;
        sqlx::query("INSERT INTO memory_feedback(id,binding_id,tenant_id,receipt_id,item_id,item_revision,source,signal,score,actor_id,handoff_id,model_identity,reason) VALUES(gen_random_uuid(),$1,$2,$3,$4,$5,'judged.v1',$6,$7,$8,$9,$10,$11) ON CONFLICT DO NOTHING")
            .bind(binding).bind(r.scope.tenant_id).bind(w.receipt).bind(&w.item).bind(w.revision).bind(result["output"]["verdict"].as_str().ok_or(jobs::Error::Invalid)?).bind(result["output"]["score"].as_f64().ok_or(jobs::Error::Invalid)?).bind(r.scope.actor_id).bind(w.handoff).bind(&result["model"]).bind(result["output"]["reason"].as_str()).execute(&mut **tx).await?;
        sqlx::query("UPDATE memory_feedback_judge_queue SET state='completed' WHERE handoff_id=$1 AND receipt_id=$2 AND item_id=$3").bind(w.handoff).bind(w.receipt).bind(w.item).execute(&mut **tx).await?;
        sqlx::query("UPDATE memory_item_store_state SET snapshot_revision=snapshot_revision+1 WHERE binding_id=$1").bind(binding).execute(&mut **tx).await?;
        Ok(())
    }
}

fn compact_memory(memory: &Value) -> Value {
    let mut value = serde_json::Map::new();
    for key in ["title", "summary", "content", "kind", "applicability"] {
        if let Some(field) = memory.get(key) {
            value.insert(key.into(), field.clone());
        }
    }
    // Typed operational content is part of what was delivered, unlike its
    // revision hashes or custody metadata. Keep the actual steps/targets.
    if let Some(operational) = memory["metadata"]["operational"].as_object() {
        let mut definition = serde_json::Map::new();
        for key in ["steps", "success_criteria", "targets"] {
            if let Some(field) = operational.get(key) {
                definition.insert(key.into(), field.clone());
            }
        }
        if !definition.is_empty() {
            value.insert("operational".into(), Value::Object(definition));
        }
    }
    Value::Object(value)
}

fn outcome(run: &Value) -> Value {
    json!({
        "summary": super::signals::outcome_summary(run["summary"].as_str().unwrap_or("")),
        "files_touched": run["files_touched"],
        "commands_run": run["commands_run"],
        "phase": run["phase"],
    })
}

fn store_reason(e: &Error) -> &'static str {
    match e {
        Error::Denied => "denied",
        Error::Conflict => "conflict",
        _ => "not_found",
    }
}
async fn settle(
    a: &mut Access,
    handoff: Uuid,
    receipt: Uuid,
    item: &str,
    reason: &str,
) -> jobs::Result<()> {
    sqlx::query("UPDATE memory_feedback_judge_queue SET state='settled',settlement_reason=$4 WHERE handoff_id=$1 AND receipt_id=$2 AND item_id=$3 AND state='pending'")
        .bind(handoff).bind(receipt).bind(item).bind(reason).execute(&mut *a.tx).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usefulness_fingerprints_are_not_evidence_but_claim_secrets_still_fail() {
        let digest = "c625e834c8a647c371d6fea9753413108aa92753798be7f3d3ba54c7cc243fb2e";
        let mut memory = json!({"title":"Use an isolated test database", "content":"Run tests in a disposable database.", "source_hash":digest});
        let request = |m| {
            json!(Request::new(
                GenerationMode::Usefulness,
                json!({"memory":m,"run":{},"injection":{}})
            ))
        };
        assert!(crate::memory::providers::generation::request(&request(memory.clone())).is_err());
        assert!(
            crate::memory::providers::generation::request(&request(compact_memory(&memory)))
                .is_ok()
        );
        memory["metadata"] = json!({"operational":{"reference_revision":digest,"steps":["Use a disposable database"],"success_criteria":["Tests pass"]}});
        let projected = compact_memory(&memory);
        assert_eq!(
            projected["operational"]["steps"][0],
            "Use a disposable database"
        );
        assert_eq!(
            projected["operational"]["success_criteria"][0],
            "Tests pass"
        );
        assert!(projected["operational"]["reference_revision"].is_null());
        assert!(crate::memory::providers::generation::request(&request(projected)).is_ok());
        memory["content"] = json!("password=synthetic-must-not-leave");
        assert!(
            crate::memory::providers::generation::request(&request(compact_memory(&memory)))
                .is_err()
        );
    }
}
