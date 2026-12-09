use super::*;
use sha2::{Digest, Sha256};
use sqlx::Row;
type CandidateSet = Vec<(Record, Option<f32>)>;

impl Retrieval {
    pub(super) async fn gate(&self, scope: &Scope, fence: &Fence) -> Result<Access> {
        let a = self.store.access(scope, fence, "recall", false).await?;
        if a.effective_mode() == Mode::Off {
            return Err(Error::Denied);
        }
        Ok(a)
    }
    pub(super) async fn selection_gate(&self, scope: &Scope, fence: &Fence) -> Result<Access> {
        let a = self.store.selection_access(scope, fence).await?;
        if a.effective_mode() == Mode::Off {
            return Err(Error::Denied);
        }
        Ok(a)
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn selection_finish(
        &self,
        a: Access,
        scope: &Scope,
        fence: &Fence,
        q: &Recall,
        hook: bool,
        purpose: Purpose,
        retryable: &mut bool,
    ) -> Result<Access> {
        let snapshot = a.snapshot;
        // No candidate-read transaction commits. Final admission uses the
        // caller's original grant/fence, never a refreshed policy epoch.
        a.tx.rollback().await?;
        let a = self.query_gate(scope, fence, q, hook, purpose).await?;
        if a.snapshot != snapshot {
            *retryable = true;
            timing::transition(timing::Change::Corpus, timing::snapshot_started());
            return Err(Error::Conflict);
        }
        Ok(a)
    }
    pub(super) async fn query_gate(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: &Recall,
        hook: bool,
        purpose: Purpose,
    ) -> Result<Access> {
        // Repeat-session feedback advances the source snapshot. Its transaction
        // must start as a writer instead of upgrading a shared delivery lock.
        // Read-only modes/grants and recalls without sessions remain shared.
        let learns = matches!(purpose, Purpose::Recall)
            && q.session_id.is_some()
            && fence.mode == Mode::Learn
            && !fence.paused
            && !scope.read_only
            && automatic::skip_reason(q, hook).is_none();
        if !learns {
            return self.gate(scope, fence).await;
        }
        let a = self.store.recall_feedback_access(scope, fence).await?;
        if a.effective_mode() == Mode::Off {
            return Err(Error::Denied);
        }
        Ok(a)
    }
    pub(super) async fn config(
        &self,
        a: &mut Access,
    ) -> Result<(Option<ModelSpace>, bool, bool, i64)> {
        let row = sqlx::query("SELECT model_space,provider_allowed,cloud_allowed,revision FROM memory_retrieval_config WHERE binding_id=$1 FOR SHARE")
            .bind(a.scope.binding_id).fetch_optional(&mut *a.tx).await?;
        match row {
            None => Ok((None, false, false, 0)),
            Some(r) => Ok((
                r.try_get::<Option<Value>, _>("model_space")?
                    .map(serde_json::from_value)
                    .transpose()?,
                r.try_get("provider_allowed")?,
                r.try_get("cloud_allowed")?,
                r.try_get("revision")?,
            )),
        }
    }
    pub(in crate::memory) async fn candidates(
        &self,
        a: &mut Access,
        q: &Recall,
        vector: Option<&provider::Embedding>,
    ) -> Result<Vec<(Record, Option<f32>)>> {
        Ok(self.candidates_with_evidence(a, q, vector, false).await?.0)
    }
    pub(super) async fn candidates_with_evidence(
        &self,
        a: &mut Access,
        q: &Recall,
        vector: Option<&provider::Embedding>,
        evidence: bool,
    ) -> Result<(CandidateSet, Option<Value>)> {
        timing::checkpoint(timing::Stage::CandidateSql).await;
        #[cfg(test)]
        let mut profile = super::profile::Timeline::new("candidates");
        let at = q.as_of.as_deref().map(timestamp).transpose()?;
        let valid = q
            .valid_at
            .as_deref()
            .or(q.as_of.as_deref())
            .map(timestamp)
            .transpose()?
            .unwrap_or_else(OffsetDateTime::now_utc);
        let terms = super::query::tsquery(&q.query);
        // Every candidate leg shares the same SQL prefilter. The provider never
        // sees inaccessible rows, even as omission counts or vector candidates.
        let mut sql = format!(include_str!("candidates.sql"), VISIBLE = VISIBLE);
        if evidence {
            sql = diagnostics::candidate_sql(&sql);
        }
        // Index accounting uses the configured space even after an embedding
        // failure. The vector leg remains disabled without a query vector.
        let space = if evidence && vector.is_none() {
            self.config(a)
                .await?
                .0
                .map(serde_json::to_value)
                .transpose()?
        } else {
            vector.map(|e| serde_json::to_value(&e.space)).transpose()?
        };
        // This bounded OLTP query can cross PostgreSQL's JIT threshold on a
        // custom plan. Compiling hundreds of functions consumed ~3 seconds
        // before reranking, versus ~420 ms without JIT on the same plan.
        // Keep compilation out of the recall deadline, without changing the
        // global/session default or the candidate selection semantics.
        sqlx::query("SET LOCAL jit=off").execute(&mut *a.tx).await?;
        let rows = sqlx::query(&sql)
            .bind(a.scope.tenant_id)
            .bind(a.scope.binding_id)
            .bind(&a.scope.sensitivities)
            .bind(at)
            .bind(valid)
            .bind(&q.entity_id)
            .bind(&q.allowed_sensitivities)
            .bind(q.include_historical_workspaces)
            .bind(q.workspace_id.map(|id| id.to_string()))
            .bind(q.observation_id.map(|id| id.to_string()))
            .bind(terms)
            .bind(vector.map(|e| e.vector.clone()))
            .bind(space)
            .bind(identifiers::scope_identifiers(q))
            .bind(crate::memory::feedback::policy::memory_query_cluster(
                &q.query,
            ))
            .fetch_all(&mut *a.tx)
            .await?;
        #[cfg(test)]
        profile.mark("candidate_sql");
        timing::checkpoint(timing::Stage::CandidateHydration).await;
        let mut result = Vec::new();
        let mut counts = None;
        for row in rows {
            if evidence && counts.is_none() {
                counts = Some(row.try_get::<Value, _>("causal_counts")?);
            }
            let Some(payload) = row.try_get::<Option<Value>, _>("payload")? else {
                continue;
            };
            let mut r: Record = serde_json::from_value(payload)?;
            r.extensions.insert(
                "fts_rank".into(),
                json!(row.try_get::<Option<f32>, _>("fts_rank")?),
            );
            // Derive ranking signals from eligible receipts in the same bounded
            // query. Retired labels cannot survive through stale payload fields.
            r.extensions.insert(
                "usefulness_score".into(),
                json!(row.try_get::<f64, _>("usefulness_score")?),
            );
            r.extensions.insert(
                "authoritative_feedback".into(),
                json!(row.try_get::<bool, _>("authoritative_feedback")?),
            );
            r.extensions.insert(
                "staleness_flag".into(),
                json!(row.try_get::<Option<String>, _>("staleness_flag")?),
            );
            r.extensions.insert(
                "strength".into(),
                json!(1.0 + (row.try_get::<i64, _>("positives")? as f64).ln_1p()),
            );
            if let Some(at) = row.try_get::<Option<OffsetDateTime>, _>("last_used_at")? {
                r.extensions.insert(
                    "last_used_at".into(),
                    json!(crate::memory::store::items::formatted(at)),
                );
            }
            a.authorize_record(&r)?;
            if let domain::Applicability::BusinessContext { scope } = &r.applicability {
                a.business_source(scope).await?;
            }
            if domain::policy::recallable(&r, &selection(q, &a.scope), valid)
                && crate::memory::operational::recallable(a, &r).await?
            {
                result.push((
                    r,
                    row.try_get::<Option<f64>, _>("semantic")?.map(|s| s as f32),
                ));
            }
        }
        #[cfg(test)]
        {
            profile.mark("candidate_hydration_policy");
            profile.end(true);
        }
        if let Some(counts) = counts.as_mut() {
            counts["hydrated_eligible_candidates"] = json!(result.len());
        }
        #[cfg(test)]
        crate::memory::graph::connections::discover(a, q, &mut result).await?;
        Ok((result, counts))
    }
    pub(super) fn cache_key(
        scope: &Scope,
        fence: &Fence,
        q: &Recall,
        snapshot: i64,
        config: i64,
        space: &Option<ModelSpace>,
    ) -> Result<String> {
        let mut selection = q.clone();
        selection.automatic_event_id = None;
        selection.composition = None;
        Ok(hex::encode(Sha256::digest(serde_json::to_vec(&(
            scope,
            fence,
            &selection,
            snapshot,
            config,
            space,
            BUILD,
            diagnostics::enabled(),
            diagnostics::candidates_enabled(),
        ))?)))
    }
    pub(super) async fn cached(a: &mut Access, key: &str) -> Result<Option<SelectionResult>> {
        let value: Option<Value> = sqlx::query_scalar("SELECT selection FROM memory_retrieval_cache WHERE binding_id=$1 AND cache_key=$2 AND expires_at>clock_timestamp()")
            .bind(a.scope.binding_id).bind(key).fetch_optional(&mut *a.tx).await?;
        value
            .map(serde_json::from_value)
            .transpose()
            .map_err(Into::into)
    }
    pub(super) async fn cache(a: &mut Access, key: &str, value: &SelectionResult) -> Result<()> {
        // Concurrent misses must not queue on the same cache row while holding
        // shared delivery fences. One publisher performs bounded maintenance;
        // every other request still delivers and records its computed recall.
        // Cache publication is optional, unlike receipts or background work.
        let publish: bool =
            sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended($1,948612))")
                .bind(a.scope.binding_id.to_string())
                .fetch_one(&mut *a.tx)
                .await?;
        if !publish {
            return Ok(());
        }
        // Bounded by binding; an eviction affects performance only.
        sqlx::query("DELETE FROM memory_retrieval_cache WHERE binding_id=$1 AND (expires_at<=clock_timestamp() OR cache_key IN (SELECT cache_key FROM memory_retrieval_cache WHERE binding_id=$1 ORDER BY expires_at DESC OFFSET 127))")
            .bind(a.scope.binding_id).execute(&mut *a.tx).await?;
        sqlx::query("INSERT INTO memory_retrieval_cache(binding_id,cache_key,selection,expires_at) VALUES($1,$2,$3,clock_timestamp()+interval '30 seconds') ON CONFLICT(binding_id,cache_key) DO UPDATE SET selection=excluded.selection,expires_at=excluded.expires_at")
            .bind(a.scope.binding_id).bind(key).bind(serde_json::to_value(value)?).execute(&mut *a.tx).await?;
        Ok(())
    }
}
