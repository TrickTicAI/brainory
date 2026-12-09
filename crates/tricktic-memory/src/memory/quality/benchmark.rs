//! Frozen real recall questions; only aggregate metadata leaves this module.
use super::*;
use memory_protocol::memory::Mode;
const VERSION: &str = "tricktic.memory.benchmark.v1";
const MAX_CASES: i64 = 200;
const AUTO_THRESHOLD: i64 = 20;

fn visible(saved: &Scope, current: &Scope) -> bool {
    saved.sensitivities.len() == current.sensitivities.len() && receipt_visible(saved, current)
}
// An owner may grade receipts created with a narrower agent ceiling. Replay
// retains that original ceiling; broader receipt/set visibility never follows.
fn receipt_visible(saved: &Scope, current: &Scope) -> bool {
    saved.tenant_id == current.tenant_id
        && saved.binding_id == current.binding_id
        && saved.authority_id == current.authority_id
        && saved.authority_epoch == current.authority_epoch
        && saved.repository_id == current.repository_id
        && saved.scope_type == current.scope_type
        && saved.upstream_project_id == current.upstream_project_id
        && saved
            .sensitivities
            .iter()
            .all(|v| current.sensitivities.contains(v))
}
async fn set(a: &mut Access, id: Uuid) -> Result<OffsetDateTime> {
    let (scope, at): (Value, OffsetDateTime) = sqlx::query_as(
        "SELECT scope,created_at FROM memory_benchmark_sets WHERE id=$1 AND binding_id=$2",
    )
    .bind(id)
    .bind(a.scope.binding_id)
    .fetch_optional(&mut *a.tx)
    .await?
    .ok_or(Error::NotFound)?;
    if !visible(&serde_json::from_value(scope)?, &a.scope) {
        return Err(Error::NotFound);
    }
    Ok(at)
}
async fn sources_visible(a: &mut Access, ids: &[String]) -> Result<bool> {
    for id in ids {
        match a.authorize_evidence_source(id).await {
            Ok(()) => {}
            Err(Error::NotFound | Error::Denied) => return Ok(false),
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}
impl Quality {
    /// A caller-selected UUID makes a freeze retry return the same immutable set.
    pub async fn freeze_benchmark(&self, s: &Scope, f: &Fence, id: Uuid) -> Result<Value> {
        let mut a = self
            .retrieval
            .store
            .access(s, f, "memory.manage_cases", true)
            .await?;
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_benchmark_sets WHERE id=$1)")
                .bind(id)
                .fetch_one(&mut *a.tx)
                .await?;
        if exists {
            set(&mut a, id).await?;
        } else {
            sqlx::query("INSERT INTO memory_benchmark_sets(id,binding_id,scope) VALUES($1,$2,$3)")
                .bind(id)
                .bind(s.binding_id)
                .bind(json!(s))
                .execute(&mut *a.tx)
                .await?;
            // Explicit marks outrank model verdicts; weaker/unknown labels never
            // silently replace a frozen judgement. Deterministic, bounded cohort.
            let rows = sqlx::query("SELECT r.id,r.snapshot,r.selection,jsonb_agg(jsonb_build_object('id',v.id,'item_id',v.item_id,'signal',v.signal) ORDER BY v.item_id) AS labels FROM memory_retrieval_receipts r JOIN memory_feedback_votes v ON v.receipt_id=r.id WHERE r.binding_id=$1 AND r.recall_request IS NOT NULL AND r.snapshot IS NOT NULL AND v.source IN ('explicit.v1','judged.v1') AND v.signal IN ('positive','negative','mixed') GROUP BY r.id ORDER BY r.created_at DESC,r.id LIMIT $2")
                .bind(s.binding_id).bind(MAX_CASES).fetch_all(&mut *a.tx).await?;
            for row in rows {
                let snapshot: Snapshot = serde_json::from_value(row.try_get("snapshot")?)?;
                if !receipt_visible(&snapshot.scope, s) {
                    continue;
                }
                let labels: Vec<Value> = serde_json::from_value(row.try_get("labels")?)?;
                let selection: Value = row.try_get("selection")?;
                let mut ids = selection
                    .as_array()
                    .ok_or(Error::Invalid)?
                    .iter()
                    .filter_map(|v| v["id"].as_str().map(str::to_owned))
                    .collect::<Vec<_>>();
                ids.extend(
                    labels
                        .iter()
                        .filter_map(|v| v["item_id"].as_str().map(str::to_owned)),
                );
                ids.sort();
                ids.dedup();
                if !sources_visible(&mut a, &ids).await? {
                    continue;
                }
                let receipt: Uuid = row.try_get("id")?;
                sqlx::query("INSERT INTO memory_benchmark_cases(set_id,receipt_id,source_ids) VALUES($1,$2,$3)")
                    .bind(id).bind(receipt).bind(ids).execute(&mut *a.tx).await?;
                for label in labels {
                    sqlx::query("INSERT INTO memory_benchmark_labels(set_id,receipt_id,feedback_id,item_id,signal) VALUES($1,$2,$3,$4,$5)")
                        .bind(id).bind(receipt).bind(serde_json::from_value::<Uuid>(label["id"].clone())?)
                        .bind(label["item_id"].as_str().ok_or(Error::Invalid)?)
                        .bind(label["signal"].as_str().ok_or(Error::Invalid)?).execute(&mut *a.tx).await?;
                }
            }
        }
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM memory_benchmark_cases WHERE set_id=$1")
                .bind(id)
                .fetch_one(&mut *a.tx)
                .await?;
        a.commit().await?;
        Ok(
            json!({"contract_version":VERSION,"version_id":id,"cases":count,"maximum_cases":MAX_CASES}),
        )
    }

    pub async fn replay_benchmark(
        &self,
        s: &Scope,
        f: &Fence,
        id: Uuid,
        run: Uuid,
        setting: &str,
    ) -> Result<Value> {
        if env!("MEMORY_BUILD_COMMIT").len() != 40 {
            return Err(Error::Unavailable);
        }
        if !["lexical_v1", "lexical_strict_v1", "automatic_precision_v1"].contains(&setting) {
            return Err(Error::Invalid);
        }
        let mut a = self
            .retrieval
            .store
            .access(s, f, "memory.manage_cases", true)
            .await?;
        if a.effective_mode() == Mode::Off || !s.capabilities.iter().any(|v| v == "recall") {
            return Err(Error::Denied);
        }
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,55))")
            .bind(run.to_string())
            .execute(&mut *a.tx)
            .await?;
        let at = set(&mut a, id).await?;
        let saved: Option<(Uuid, String, Value)> =
            sqlx::query_as("SELECT set_id,setting,report FROM memory_benchmark_runs WHERE id=$1")
                .bind(run)
                .fetch_optional(&mut *a.tx)
                .await?;
        if let Some((saved_id, saved_setting, report)) = saved {
            if saved_id != id || saved_setting != setting {
                return Err(Error::Conflict);
            }
            a.commit().await?;
            return Ok(report);
        }
        // Keep normal authority/state locks in the admission transaction while
        // replay uses a separate, database-enforced read-only consistent snapshot.
        // Restore the admission transaction before publishing the aggregate and
        // its final credential/runtime checks. No query or selected IDs escape.
        let mut read = self.retrieval.store.context().pool().begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *read)
            .await?;
        sqlx::query("SET LOCAL statement_timeout='30s'")
            .execute(&mut *read)
            .await?;
        let admission = std::mem::replace(&mut a.tx, read);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(120),
            self.benchmark_counts(&mut a, id, at, setting),
        )
        .await;
        let read = std::mem::replace(&mut a.tx, admission);
        read.rollback().await?;
        let (counts, members) = result.map_err(|_| Error::Expired)??;
        // Source retirement can occur outside ordinary item writes. Refuse to
        // publish if membership disappeared while the read snapshot was running.
        let current: Vec<Uuid> = sqlx::query_scalar("SELECT receipt_id FROM memory_benchmark_cases WHERE set_id=$1 ORDER BY receipt_id FOR SHARE")
            .bind(id).fetch_all(&mut *a.tx).await?;
        if current != members {
            return Err(Error::Conflict);
        }
        let report = json!({"contract_version":VERSION,"id":run,"version_id":id,
            "release_commit":env!("MEMORY_BUILD_COMMIT"),"build_dirty":env!("MEMORY_BUILD_DIRTY") == "true",
            "retrieval_build":crate::memory::retrieval::BUILD,"setting":setting,"source_revision":a.snapshot,
            "evaluation_time":crate::memory::store::items::formatted(at),"read_only":true,
            "status":if counts.cases == 0 {"no_cases"} else {"completed"},"metrics":counts.report()});
        sqlx::query(
            "INSERT INTO memory_benchmark_runs(id,set_id,setting,report) VALUES($1,$2,$3,$4)",
        )
        .bind(run)
        .bind(id)
        .bind(setting)
        .bind(&report)
        .execute(&mut *a.tx)
        .await?;
        a.commit().await?;
        Ok(report)
    }

    async fn benchmark_counts(
        &self,
        a: &mut Access,
        id: Uuid,
        at: OffsetDateTime,
        setting: &str,
    ) -> Result<(Counts, Vec<Uuid>)> {
        let rows = sqlx::query("SELECT c.receipt_id,c.source_ids,r.recall_request,r.snapshot,r.hook,jsonb_object_agg(l.item_id,l.signal) AS labels FROM memory_benchmark_cases c JOIN memory_retrieval_receipts r ON r.id=c.receipt_id JOIN memory_benchmark_labels l ON l.set_id=c.set_id AND l.receipt_id=c.receipt_id WHERE c.set_id=$1 AND NOT r.invalidated AND r.recall_request IS NOT NULL AND r.snapshot IS NOT NULL GROUP BY c.set_id,c.receipt_id,r.id ORDER BY c.receipt_id")
            .bind(id).fetch_all(&mut *a.tx).await?;
        let mut counts = Counts::default();
        let mut members = Vec::new();
        for row in rows {
            let snapshot: Snapshot = serde_json::from_value(row.try_get("snapshot")?)?;
            if !receipt_visible(&snapshot.scope, &a.scope)
                || !sources_visible(a, &row.try_get::<Vec<String>, _>("source_ids")?).await?
            {
                return Err(Error::Conflict);
            }
            let mut q: Recall = serde_json::from_value(row.try_get("recall_request")?)?;
            // The setting fixes top-3 accepted-item retrieval and temporal policy;
            // corpus changes are disclosed separately by source_revision.
            q.budget.max_items = Some(3);
            if q.valid_at.is_none() {
                q.valid_at = Some(
                    q.as_of
                        .clone()
                        .unwrap_or_else(|| crate::memory::store::items::formatted(at)),
                );
            }
            if q.allowed_sensitivities.is_empty() {
                q.allowed_sensitivities = snapshot.scope.sensitivities.clone();
            }
            let ids = self
                .retrieval
                .benchmark_ids(
                    a,
                    &q,
                    row.try_get("hook")?,
                    at,
                    setting == "lexical_strict_v1",
                    setting == "automatic_precision_v1",
                )
                .await?;
            counts.add(&row.try_get("labels")?, &ids);
            members.push(row.try_get("receipt_id")?);
        }
        Ok((counts, members))
    }

    /// Explicit release replay for callers with an already frozen set. The
    /// independent worker automates freezing and weekly/release runs separately.
    pub async fn benchmark_release(&self, s: &Scope, f: &Fence) -> Result<Value> {
        use sha2::{Digest, Sha256};
        if !s.capabilities.iter().any(|v| v == "memory.manage_cases")
            || !s.capabilities.iter().any(|v| v == "recall")
        {
            return Ok(json!({"status":"missing_benchmark_capability"}));
        }
        let sets = self.benchmarks(s, f).await?;
        let Some(id) = sets["sets"]
            .as_array()
            .and_then(|v| v.first())
            .map(|v| v["version_id"].clone())
        else {
            return Ok(json!({"status":"no_frozen_set"}));
        };
        let id: Uuid = serde_json::from_value(id)?;
        let hash = Sha256::digest(format!(
            "benchmark-release-v1:{id}:{}:{}",
            env!("MEMORY_BUILD_COMMIT"),
            env!("MEMORY_BUILD_DIRTY")
        ));
        let run = Uuid::from_bytes(hash[..16].try_into().map_err(|_| Error::Invalid)?);
        self.replay_benchmark(s, f, id, run, "lexical_v1").await
    }

    pub async fn benchmarks(&self, s: &Scope, f: &Fence) -> Result<Value> {
        let mut a = self
            .retrieval
            .store
            .access(s, f, "memory.inspect", false)
            .await?;
        let rows = sqlx::query("SELECT b.id,b.scope,b.created_at,b.automatic_threshold,(SELECT count(*) FROM memory_benchmark_cases c WHERE c.set_id=b.id) AS cases FROM memory_benchmark_sets b WHERE binding_id=$1 ORDER BY created_at DESC,id DESC LIMIT 50")
            .bind(s.binding_id).fetch_all(&mut *a.tx).await?;
        let mut sets = Vec::new();
        for row in rows {
            if !visible(&serde_json::from_value(row.try_get("scope")?)?, s) {
                continue;
            }
            let id: Uuid = row.try_get("id")?;
            let mut runs: Vec<Value> = sqlx::query_scalar("SELECT report || jsonb_build_object('created_at',created_at) FROM memory_benchmark_runs WHERE set_id=$1 ORDER BY sequence DESC LIMIT 51")
                .bind(id).fetch_all(&mut *a.tx).await?;
            for i in 0..runs.len().min(50) {
                runs[i]["difference_from_previous"] = runs
                    .get(i + 1)
                    .map(|p| difference(&runs[i], p))
                    .unwrap_or(Value::Null);
            }
            runs.truncate(50);
            sets.push(json!({"version_id":id,"created_at":crate::memory::store::items::formatted(row.try_get("created_at")?),"cases":row.try_get::<i64,_>("cases")?,"automatic_threshold":row.try_get::<Option<i64>,_>("automatic_threshold")?,"runs":runs}));
        }
        a.commit().await?;
        let latest = sets
            .iter()
            .flat_map(|s| s["runs"].as_array().into_iter().flatten())
            .max_by_key(|r| r["created_at"].as_str().unwrap_or(""))
            .cloned();
        let reason = if latest.as_ref().is_some_and(|r| r["status"] == "no_cases") {
            Some("The latest frozen set has no eligible cases.")
        } else if latest.is_some() {
            None
        } else {
            Some("No benchmark result yet. Freeze and run a benchmark on demand.")
        };
        Ok(
            json!({"contract_version":VERSION,"sets":sets,"latest":latest,"reason":reason,"automatic_threshold":AUTO_THRESHOLD}),
        )
    }
}
fn difference(current: &Value, previous: &Value) -> Value {
    let mut delta = json!({"previous_id":previous["id"],"corpus_changed":current["source_revision"] != previous["source_revision"]});
    for metric in [
        "p_at_1",
        "p_at_3",
        "positive_hit_rate",
        "empty_rate",
        "judged_negative_in_top3_rate",
        "judged_coverage_at_3",
    ] {
        delta[metric] = json!(current["metrics"][metric]
            .as_f64()
            .zip(previous["metrics"][metric].as_f64())
            .map(|(a, b)| a - b));
    }
    delta
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn benchmark_deltas_keep_memuse39_denominators_and_nulls() {
        let mut before = Counts::default();
        let mut after = Counts::default();
        let labels = json!({"yes":"positive","no":"negative"});
        before.add(&labels, &["yes".into(), "no".into()]);
        before.add(&labels, &[]);
        after.add(&labels, &["unknown".into(), "yes".into()]);
        after.add(&labels, &["yes".into()]);
        let delta = difference(
            &json!({"metrics":after.report(),"source_revision":2}),
            &json!({"id":"previous","metrics":before.report(),"source_revision":1}),
        );
        assert_eq!(delta["p_at_1"], 0.0);
        assert_eq!(delta["positive_hit_rate"], 0.5);
        assert_eq!(delta["empty_rate"], -0.5);
        assert_eq!(delta["judged_negative_in_top3_rate"], -0.5);
        assert_eq!(delta["corpus_changed"], true);
        assert!(difference(
            &json!({"metrics":Counts::default().report()}),
            &json!({"metrics":before.report()})
        )["p_at_1"]
            .is_null());
    }
}
