//! Reviewed regression cases and aggregate quality. Replays never learn.
mod alarms;
pub(in crate::memory) mod audit;
pub(in crate::memory) mod audit_status;
mod automatic;
mod benchmark;
mod cases;
pub(in crate::memory) mod causal_ab;
mod cohorts;
pub mod criteria;
mod grader;
mod improvement;
mod managed_cli;
mod metrics;
mod reliability;
pub mod report;
mod schedule;
pub mod scorecard;
mod series;
use crate::memory::{
    domain::Record,
    retrieval::{Purpose, Retrieval},
    store::items::{Access, Error, ItemStore, Result},
};
pub use cases::Case;
use memory_protocol::{
    memory::{
        retrieval::{Recall, Snapshot},
        Fence, Scope,
    },
    Uuid,
};
pub use metrics::Counts;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::Row;
use time::OffsetDateTime;
#[derive(Clone)]
pub struct Quality {
    pub retrieval: Retrieval,
}
impl Quality {
    pub fn new(store: ItemStore) -> Self {
        Self {
            retrieval: Retrieval {
                store,
                provider: None,
            },
        }
    }
    pub async fn live_eval(&self, s: &Scope, f: &Fence) -> Result<Value> {
        let mut a = self
            .retrieval
            .store
            .access(s, f, "memory.inspect", false)
            .await?;
        let rows:Vec<(Value,Value,Value,bool,Value)>=sqlx::query_as("SELECT r.recall_request,r.snapshot,jsonb_agg(jsonb_build_object('item_id',l.item_id,'verdict',l.signal,'note',coalesce(l.reason,''),'title',coalesce(v.payload->>'title',''),'scope_type',v.payload->>'scope_type','scope_id',v.payload->>'scope_id','status',v.status,'is_latest',v.is_latest) ORDER BY l.item_id),r.hook,r.selection FROM memory_retrieval_receipts r JOIN memory_feedback_eligible l ON l.receipt_id=r.id JOIN memory_item_versions v ON v.tenant_id=l.tenant_id AND v.id=l.item_id WHERE r.binding_id=$1 AND r.recall_request IS NOT NULL AND r.snapshot IS NOT NULL AND l.source='judged.v1' AND l.signal IN ('positive','negative','mixed') AND v.sensitivity=ANY($2) AND r.created_at>clock_timestamp()-interval '30 days' GROUP BY r.id ORDER BY r.created_at DESC,r.id LIMIT 200")
            .bind(s.binding_id).bind(&s.sensitivities).fetch_all(&mut *a.tx).await?;
        a.commit().await?;
        let total = rows.len();
        let started = tokio::time::Instant::now();
        let deadline = started + std::time::Duration::from_secs(240);
        let mut counts = Counts::default();
        let mut observed = Counts::default();
        let mut classes = cohorts::CLASSES
            .into_iter()
            .map(|class| {
                (
                    class,
                    (Counts::default(), Counts::default(), 0usize, 0usize),
                )
            })
            .collect::<std::collections::BTreeMap<_, _>>();
        let mut unavailable = 0;
        let mut degraded = 0;
        let mut timed_out = false;
        let mut semantic = 0;
        let mut reranked = 0;
        // Four bounded cases at a time; no detached tasks or unbounded provider
        // fan-out. A cancelled/expired run reports partial evidence, never zero.
        for chunk in rows.chunks(4) {
            let mut jobs = tokio::task::JoinSet::new();
            for (query, snapshot, labels, hook, selection) in chunk.iter().cloned() {
                let retrieval = self.retrieval.clone();
                let scope = s.clone();
                let fence = f.clone();
                jobs.spawn(async move {
                    let snapshot: Snapshot = serde_json::from_value(snapshot)?;
                    if snapshot.scope.binding_id != scope.binding_id {
                        return Err(Error::Denied);
                    }
                    let mut q: Recall = serde_json::from_value(query)?;
                    q.budget.max_items = Some(8);
                    q.allowed_sensitivities = snapshot
                        .scope
                        .sensitivities
                        .iter()
                        .filter(|v| scope.sensitivities.contains(v))
                        .cloned()
                        .collect();
                    if q.allowed_sensitivities.is_empty() {
                        return Err(Error::Denied);
                    }
                    let text = q.query.clone();
                    let result = retrieval
                        .recall_for(&scope, &fence, q, hook, Purpose::RecallTest)
                        .await?;
                    Ok::<_, Error>((text, labels, selection, result))
                });
            }
            while !jobs.is_empty() {
                let next = tokio::time::timeout_at(deadline, jobs.join_next()).await;
                match next {
                    Ok(Some(Ok(Ok((query, metadata, selection, result))))) => {
                        let labels: Vec<cohorts::Label> = serde_json::from_value(metadata)?;
                        let signals = Value::Object(
                            labels
                                .iter()
                                .map(|l| (l.item_id.clone(), json!(l.verdict)))
                                .collect(),
                        );
                        let ids: Vec<String> =
                            serde_json::from_value(result["memory_item_ids"].clone())?;
                        let returned = selection
                            .as_array()
                            .ok_or(Error::Invalid)?
                            .iter()
                            .filter_map(|v| v["id"].as_str().map(str::to_owned))
                            .collect::<Vec<_>>();
                        counts.add(&signals, &ids);
                        observed.add(&signals, &returned);
                        degraded += usize::from(result["degraded"] == true);
                        semantic += usize::from(result["semantic_available"] == true);
                        reranked += usize::from(result["reranking"]["applied"] == true);
                        for class in cohorts::CLASSES {
                            let negative = labels
                                .iter()
                                .filter(|l| {
                                    l.verdict == "negative"
                                        && cohorts::failure_class(
                                            &query,
                                            &s.scope_type,
                                            &s.upstream_project_id,
                                            l,
                                        ) == class
                                })
                                .collect::<Vec<_>>();
                            if negative.is_empty() {
                                continue;
                            }
                            let cohort = classes.get_mut(class).expect("fixed classes");
                            cohort.0.add(&signals, &returned);
                            cohort.1.add(&signals, &ids);
                            cohort.2 += negative.len();
                            cohort.3 += ids
                                .iter()
                                .take(3)
                                .filter(|id| negative.iter().any(|l| &l.item_id == *id))
                                .count();
                        }
                    }
                    Ok(Some(_)) => unavailable += 1,
                    Ok(None) => break,
                    Err(_) => {
                        timed_out = true;
                        jobs.abort_all();
                        break;
                    }
                }
            }
            if timed_out {
                break;
            }
        }
        unavailable = unavailable.max(total - counts.cases);
        let mut report = counts.report();
        report["observed"] = observed.report();
        report["overall"] = counts.report();
        report["by_scope"] = json!([{ "scope":{"type":s.scope_type,"id":s.upstream_project_id},"observed":observed.report(),"replay":counts.report()}]);
        report["by_failure_class"]=json!(classes.into_iter().map(|(key,(before,after,negatives,replayed))|(key,json!({"observed":before.report(),"replay":after.report(),"historical_negative_items":negatives,"replayed_negative_items_at_3":replayed}))).collect::<std::collections::BTreeMap<_,_>>());
        report["classifier"] = json!("note_metadata_v1");
        report["minimum_cases"] = json!(100);
        report["materialized_cases"] = json!(total);
        report["precision_definition"] = json!("positive_labels_over_cases_times_k_lower_bound");
        report["unavailable"] = json!(unavailable);
        report["timed_out"] = json!(timed_out);
        report["runtime_ms"] = json!(started.elapsed().as_millis() as u64);
        report["semantic_cases"] = json!(semantic);
        report["reranked_cases"] = json!(reranked);
        report["degraded_cases"] = json!(degraded);
        report["kind"] = json!("live_v1");
        report["status"] = json!(if total == 0 {
            "no_cases"
        } else if unavailable > 0 {
            "partial"
        } else if total < 100 {
            "insufficient_cases"
        } else {
            "completed"
        });
        Ok(report)
    }
    async fn managed_cli_stale(a: &mut Access) -> Result<bool> {
        Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_managed_clis c JOIN memory_facade_bindings b ON b.account_id=c.account_id WHERE b.id=$1 AND coalesce((c.state->>'checked')::bigint,extract(epoch FROM b.registered_at)::bigint) < extract(epoch FROM clock_timestamp())::bigint-10800)")
            .bind(a.scope.binding_id).fetch_one(&mut *a.tx).await?)
    }
    pub async fn alarms(&self, s: &Scope, f: &Fence) -> Result<Value> {
        let mut a = self
            .retrieval
            .store
            .access(s, f, "memory.inspect", false)
            .await?;
        let mut values:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('code',code,'active',active,'first_seen',first_seen,'changed_at',changed_at) FROM memory_quality_alarms WHERE binding_id=$1 ORDER BY code LIMIT 100")
   .bind(s.binding_id).fetch_all(&mut *a.tx).await?;
        // These content-free alarms are evaluated on read as well as the daily
        // pulse, so a failed/disabled schedule cannot hide a background stall.
        let background = Self::background_status(&mut a).await?;
        let cli_stale = Self::managed_cli_stale(&mut a).await?;
        let to = OffsetDateTime::now_utc();
        for (code, active) in [
            ("managed_cli_check_stale", cli_stale),
            (
                "judge_latency_over_one_hour",
                Self::late_judges(&mut a, to).await?,
            ),
            (
                "capture_save_needs_review",
                Self::unsaved_capture_parts(&mut a).await?,
            ),
            ("background_model_stalled", background["stalled"] == true),
            (
                "background_account_limited",
                background["paused_accounts"]
                    .as_array()
                    .is_some_and(|v| !v.is_empty()),
            ),
        ] {
            if let Some(value) = values.iter_mut().find(|v| v["code"] == code) {
                value["active"] = json!(active);
            } else {
                values
                    .push(json!({"code":code,"active":active,"first_seen":null,"changed_at":null}));
            }
        }
        let stalled = Self::usefulness_stalled(&mut a, to).await?;
        if let Some(value) = values
            .iter_mut()
            .find(|v| v["code"] == "usefulness_judge_stalled")
        {
            value["active"] = json!(stalled);
        } else {
            values.push(json!({"code":"usefulness_judge_stalled","active":stalled,"first_seen":null,"changed_at":null}));
        }
        let reliability = Self::reliability(
            &mut a,
            to.date().with_time(time::Time::MIDNIGHT).assume_utc(),
            to,
        )
        .await?;
        for (code, active) in reliability["alarms"].as_object().unwrap() {
            if let Some(value) = values.iter_mut().find(|v| v["code"] == *code) {
                value["active"] = active.clone();
            } else {
                values
                    .push(json!({"code":code,"active":active,"first_seen":null,"changed_at":null}));
            }
        }
        let automatic = Self::automatic_health(&mut a, to).await?;
        if let Some(value) = values.iter_mut().find(|v| v["code"] == automatic::CODE) {
            value["active"] = automatic["near_empty"].clone();
        } else {
            values.push(json!({"code":automatic::CODE,"active":automatic["near_empty"],"first_seen":null,"changed_at":null}));
        }
        for (code, active) in audit_status::states(&mut a.tx, s.binding_id, to).await? {
            if let Some(value) = values.iter_mut().find(|v| v["code"] == code) {
                value["active"] = json!(active);
            } else {
                values
                    .push(json!({"code":code,"active":active,"first_seen":null,"changed_at":null}));
            }
        }
        let state: Option<(bool, String)> = sqlx::query_as(
            "SELECT enabled,last_state FROM memory_quality_schedules WHERE binding_id=$1",
        )
        .bind(s.binding_id)
        .fetch_optional(&mut *a.tx)
        .await?;
        a.commit().await?;
        Ok(
            json!({"alarms":values,"schedule":state,"status":if state.is_none(){"unconfigured"}else{"configured"}}),
        )
    }
}
