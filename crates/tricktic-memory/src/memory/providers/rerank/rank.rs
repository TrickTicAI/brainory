use super::*;
use crate::memory::retrieval::timing::{self, Stage};
#[derive(Clone)]
pub struct Outcome {
    reference: Reference,
    pub scores: Vec<Score>,
    pub threshold: Option<f64>,
    pub report: Value,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct OperatingPoint {
    pub value: Option<f64>,
    pub source: &'static str,
}

impl OperatingPoint {
    const NONE: Self = Self {
        value: None,
        source: "uncalibrated",
    };
}

/// Explicit owner/learned evidence takes precedence, including a stored row
/// whose operating point is unusable. The release reference is specific to
/// the measured score contract, never a default for arbitrary providers.
pub(super) fn operating_point(s: Surface, m: &Model, stored: Option<Value>) -> OperatingPoint {
    if let Some(value) = stored {
        return OperatingPoint {
            value: value
                .as_f64()
                .filter(|v| v.is_finite() && (0.0..=1.0).contains(v)),
            source: if s == Surface::LearnedRerank {
                "learned_evaluation"
            } else {
                "stored_calibration"
            },
        };
    }
    // Literal version pins are intentional: a future adapter/catalog revision
    // must not inherit this development reference without new evidence.
    if s == Surface::Rerank
        && m.provider == "openrouter-voyage-rerank"
        && m.model == "voyageai/rerank-3"
        && m.model_revision == "rerank-3.openrouter-contract.v1"
        && m.catalog_revision == "ade.rerank.2026-09-30.v1"
        && m.capability == Capability::Rerank
        && m.parameters.is_empty()
    {
        OperatingPoint {
            value: Some(0.75),
            source: "release_reference_mem98_runtime_v1",
        }
    } else {
        OperatingPoint::NONE
    }
}
/// EX-187: one more ask after a refusal, only with this much time left: a
/// reranker answer takes about 0.5 s (0.9 s at the 90th percentile).
pub(super) const RETRY_MIN_MS: u64 = 1200;
pub(super) const RETRY_PAUSE_MS: u64 = 250;
pub(super) fn retry_refusal(
    surface: Surface,
    result: &Result<Value>,
    retried: bool,
    left_ms: u64,
) -> bool {
    surface == Surface::Rerank
        && !retried
        && matches!(result, Err(Error::Quota) | Err(Error::Busy))
        && left_ms >= RETRY_MIN_MS + RETRY_PAUSE_MS
}
#[derive(Clone, Copy)]
pub(in crate::memory) struct Budget {
    total_ms: u64,
    learned_ms: u64,
    candidate_limit: usize,
}
impl Budget {
    pub(in crate::memory) const PRODUCTION: Self = Self {
        total_ms: crate::memory::retrieval::STAGE_MS,
        learned_ms: 350,
        candidate_limit: DEFAULT_CANDIDATES,
    };
    pub(in crate::memory) fn for_lookup(total_ms: u64, task_start: bool) -> Self {
        Self {
            total_ms,
            candidate_limit: if task_start {
                MAX_CANDIDATES
            } else {
                DEFAULT_CANDIDATES
            },
            ..Self::PRODUCTION
        }
    }
    // Database behavior tests run beside hundreds of other DB tests. Admission
    // and hydration latency must not turn a healthy fake into a timeout test.
    #[cfg(test)]
    pub(super) const DATABASE_TEST: Self = Self {
        total_ms: 20_000,
        learned_ms: 10_000,
        ..Self::PRODUCTION
    };
}
/// Extra candidates must fit the same serialized request as an ordinary lookup.
/// If the original window itself is too large, normal validation still rejects it.
pub(super) fn fit_extra_candidates(request: &mut Request) -> Result<()> {
    if request.documents.len() > DEFAULT_CANDIDATES {
        let mut bytes = serde_json::to_vec(request)?.len();
        let mut keep = request.documents.len();
        for document in request.documents[DEFAULT_CANDIDATES..].iter().rev() {
            if bytes <= MAX_REQUEST_BYTES {
                break;
            }
            bytes -= serde_json::to_vec(document)?.len() + 1; // includes its array comma
            keep -= 1;
        }
        request.documents.truncate(keep);
    }
    Ok(())
}
impl Rerank {
    /// The candidate order is the already-scoped fusion order. Text is always
    /// rehydrated from current source versions; no browser text becomes memory.
    pub async fn rank(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: &memory_protocol::memory::retrieval::Recall,
        candidates: &[(String, i64)],
        purpose: memory_protocol::memory::jobs::Purpose,
    ) -> Result<Outcome> {
        self.rank_bounded(scope, fence, q, candidates, purpose, Budget::PRODUCTION)
            .await
    }

    pub(in crate::memory) async fn rank_bounded(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: &memory_protocol::memory::retrieval::Recall,
        candidates: &[(String, i64)],
        purpose: memory_protocol::memory::jobs::Purpose,
        budget: Budget,
    ) -> Result<Outcome> {
        use std::time::Duration;
        use tokio::time::Instant;
        let start = Instant::now();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(budget.total_ms);
        timing::mark(Stage::RerankAuthorization);
        let mut a =
            timing::bounded(deadline, self.store.access(scope, fence, "recall", false)).await?;
        if fence.mode == memory_protocol::memory::Mode::Off {
            return Err(Error::Denied);
        }
        let snapshot = a.snapshot;
        let selection = Selection {
            workspace_id: q.workspace_id,
            observation_id: q.observation_id,
        };
        let mut reference = Reference {
            scope: scope.clone(),
            fence: fence.clone(),
            purpose,
            workspace_id: q.workspace_id,
            observation_id: q.observation_id,
            egress_revision: 0,
            sources: vec![],
        };
        timing::mark(Stage::RerankHydration);
        let input = timing::bounded(deadline, async {
            let mut documents = Vec::new();
            let ids: Vec<_> = candidates
                .iter()
                .take(budget.candidate_limit)
                .map(|(id, _)| id.as_str())
                .collect();
            let records = source::hydrate_many(&mut a, &ids, &selection).await?;
            for ((r, _), (_, revision)) in records.iter().zip(candidates) {
                if r.revision != *revision {
                    return Err(Error::Conflict);
                }
                documents.push(Document {
                    id: r.id.clone(),
                    text: source::text_for_query(&q.query, r),
                });
            }
            let mut request = Request {
                query: q.query.clone(),
                documents,
            };
            fit_extra_candidates(&mut request)?;
            for (_, refs) in records.into_iter().take(request.documents.len()) {
                reference.sources.extend(refs);
            }
            Ok::<_, Error>(json!(request))
        })
        .await?;
        let mut attempts = Vec::new();
        // Optional absence is a normal state. Each fallback receives its own
        // fresh policy/spend admission, effect ID and usage receipt.
        // EX-187: a refusal (provider quota or rate limit, or no free slot)
        // sends nothing; the incumbent is asked once more when time is left.
        let mut surfaces =
            std::collections::VecDeque::from([Surface::LearnedRerank, Surface::Rerank]);
        let mut retried = false;
        while let Some(surface) = surfaces.pop_front() {
            timing::mark(Stage::RerankSelection);
            let (selected, point) = timing::bounded(deadline, async {
                let selected = self.providers.rerank_selection(&mut a, surface).await;
                let point = if let Ok((_, model)) = &selected {
                    Self::threshold(&mut a, surface, model).await?
                } else {
                    OperatingPoint::NONE
                };
                Ok::<_, Error>((selected, point))
            })
            .await?;
            let threshold = point.value;
            timing::bounded(deadline, a.commit()).await?;
            let remaining = budget
                .total_ms
                .saturating_sub(start.elapsed().as_millis() as u64);
            let result = if let Ok((revision, model)) = selected {
                let effect = Uuid::new_v4();
                let limit_ms = if surface == Surface::LearnedRerank {
                    remaining.min(budget.learned_ms)
                } else {
                    remaining
                };
                let result = if remaining == 0 {
                    Err(Error::Timeout)
                } else {
                    timing::mark(Stage::RerankDispatch);
                    tokio::time::timeout_at(
                        timing::dispatch_deadline(
                            (Instant::now() + Duration::from_millis(limit_ms)).min(deadline),
                            limit_ms,
                        ),
                        self.providers
                            .rerank_call(&reference, effect, surface, revision, &input),
                    )
                    .await
                    .unwrap_or_else(|_| {
                        timing::timeout();
                        Err(Error::Timeout)
                    })
                };
                timing::mark(Stage::RerankReceipt);
                let registered = timing::bounded(deadline, async {
                    timing::checkpoint(Stage::RerankReceipt).await;
                    if let Err(ref error) = result {
                        // Bounded accounting preserves unknown cost when the DB
                        // cannot settle; it never retries a sent provider call.
                        let failure = adapters::failure_of(error, limit_ms);
                        sqlx::query("UPDATE memory_provider_usage SET state='failed',failure=coalesce(failure,$2),finished_at=clock_timestamp() WHERE id=$1 AND state IN ('reserved','dispatched')")
                            .bind(effect).bind(failure).execute(&self.pool).await?;
                    }
                    let registered: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_provider_usage WHERE id=$1 AND binding_id=$2)")
                        .bind(effect).bind(scope.binding_id).fetch_one(&self.pool).await?;
                    Ok::<_, Error>(registered)
                }).await?;
                let message = result.as_ref().err().map(ToString::to_string);
                attempts.push(json!({"surface":surface,"assignment_revision":revision,"model":model.model,
                    "model_revision":model.model_revision,"usage_receipt":if registered{Some(effect)}else{None},"state":if result.is_ok(){"succeeded"}else{"fallback"},"message":message,"failure":result.as_ref().err().and_then(|e| adapters::failure_of(e, limit_ms))}));
                let left = budget
                    .total_ms
                    .saturating_sub(start.elapsed().as_millis() as u64);
                if retry_refusal(surface, &result, retried, left) {
                    retried = true;
                    surfaces.push_front(Surface::Rerank);
                    tokio::time::sleep(Duration::from_millis(RETRY_PAUSE_MS)).await;
                }
                result
            } else {
                attempts.push(json!({"surface":surface,"state":"optional_or_unavailable","message":if surface==Surface::LearnedRerank{
                    "The optional trained model is unconfigured, retired or unavailable. Recall can use the incumbent."}else{
                    "No usable incumbent provider is configured. Keep deterministic fusion ordering."}}));
                Err(Error::Unavailable)
            };
            timing::mark(Stage::RerankReadmission);
            a = timing::bounded(deadline, self.store.access(scope, fence, "recall", false)).await?;
            if a.snapshot != snapshot {
                // A feedback vote or unrelated write changes the corpus too.
                // Recheck the actual documents; a global revision alone does
                // not invalidate their scores. The retrieval caller refreshes
                // candidate selection before delivering a changed snapshot.
                timing::mark(Stage::RerankVerification);
                timing::bounded(
                    deadline,
                    source::verify(&mut a, &reference.sources, &selection),
                )
                .await?;
            }
            if let Ok(value) = result {
                response(&input, &value)?;
                let reply: Response = serde_json::from_value(value)?;
                timing::bounded(deadline, a.commit()).await?;
                return Ok(Outcome {
                    reference,
                    scores: reply.scores,
                    threshold,
                    report: json!({"applied":true,"active":surface,
                    "score_policy":if threshold.is_none(){"order_only_uncalibrated"}else if point.source=="release_reference_mem98_runtime_v1"{"model_reference_calibrated"}else{"model_calibrated"},
                    "threshold_source":point.source,
                    "threshold":threshold,"attempts":attempts,"latency_ms":start.elapsed().as_millis() as u64,
                    "candidate_limit":budget.candidate_limit,"document_preview_chars":1000,"usage":reply.usage,
                    "message":if point.source=="release_reference_mem98_runtime_v1"{"The selected model uses the release reference operating point. Explicit project calibration takes precedence."}else if threshold.is_some(){"The selected model uses its recorded frozen-fixture operating point."}else{
                        "The provider reordered candidates. Its scores cannot change abstention until model-specific fixture evidence is recorded."}}),
                });
            }
        }
        timing::bounded(deadline, a.commit()).await?;
        Ok(Outcome {
            reference,
            scores: vec![],
            threshold: None,
            report: json!({"applied":false,"active":"deterministic",
            "attempts":attempts,"latency_ms":start.elapsed().as_millis() as u64,
            "message":"Recall kept deterministic fusion and the existing local relevance policy after provider fallback."}),
        })
    }
    /// Reusing a response within one lookup never bypasses source revocation,
    /// assignment changes or a changed calibrated operating point.
    pub(in crate::memory) async fn reusable(
        &self,
        a: &mut Access,
        q: &memory_protocol::memory::retrieval::Recall,
        outcome: &Outcome,
    ) -> Result<bool> {
        if outcome.report["applied"] != true {
            return Ok(false);
        }
        source::verify(
            a,
            &outcome.reference.sources,
            &Selection {
                workspace_id: q.workspace_id,
                observation_id: q.observation_id,
            },
        )
        .await?;
        let surface: Surface = serde_json::from_value(outcome.report["active"].clone())?;
        let (revision, model) = self.providers.rerank_selection(a, surface).await?;
        let recorded = outcome.report["attempts"]
            .as_array()
            .and_then(|v| v.last())
            .and_then(|v| v["assignment_revision"].as_i64());
        let point = Self::threshold(a, surface, &model).await?;
        Ok(recorded == Some(revision)
            && point.value == outcome.threshold
            && outcome.report["threshold_source"].as_str() == Some(point.source))
    }

    async fn threshold(a: &mut Access, s: Surface, m: &Model) -> Result<OperatingPoint> {
        let value: Option<Value> = if s == Surface::LearnedRerank {
            sqlx::query_scalar("SELECT e.evidence->'challenger'->'threshold' FROM memory_rerank_serving p JOIN memory_rerank_evaluations e ON e.id=p.evaluation_id WHERE p.binding_id=$1 AND e.evidence IS NOT NULL")
                .bind(a.scope.binding_id).fetch_optional(&mut *a.tx).await?
        } else {
            sqlx::query_scalar("SELECT evidence->'metrics'->'threshold' FROM memory_rerank_calibrations WHERE binding_id=$1 AND model=$2 ORDER BY created_at DESC,id DESC LIMIT 1")
                .bind(a.scope.binding_id).bind(serde_json::to_value(m)?).fetch_optional(&mut *a.tx).await?
        };
        Ok(operating_point(s, m, value))
    }
    pub(super) async fn status(&self, a: &mut Access) -> Result<Value> {
        let incumbent = self
            .providers
            .rerank_selection(a, Surface::Rerank)
            .await
            .ok();
        let learned = self
            .providers
            .rerank_selection(a, Surface::LearnedRerank)
            .await
            .ok();
        let serving:Option<Value>=sqlx::query_scalar("SELECT jsonb_build_object('revision',revision,'artifact_id',artifact_id,'previous_artifact_id',previous_artifact_id,'evaluation_id',evaluation_id) FROM memory_rerank_serving WHERE binding_id=$1")
            .bind(a.scope.binding_id).fetch_optional(&mut *a.tx).await?;
        let artifacts:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',id,'export_id',export_id,'weights_sha256',weights_sha256,'state',state,'reason',reason,'revision',revision) FROM memory_rerank_artifacts WHERE binding_id=$1 ORDER BY created_at DESC,id DESC LIMIT 101")
            .bind(a.scope.binding_id).fetch_all(&mut *a.tx).await?;
        let more = artifacts.len() > 100;
        Ok(
            json!({"incumbent":{"state":if incumbent.is_some(){"configured"}else{"unavailable"},"selection":incumbent},
            "learned":{"state":if learned.is_some(){"selected"}else{"optional_unavailable"},"optional":true,"selection":learned},"learned_required":false,"serving":serving,
            "artifacts":artifacts.into_iter().take(100).collect::<Vec<_>>(),"more_artifacts":more,
            "local":{"state":"ready","model":"deterministic_scoped_fusion","paid_calls":false},
            "message":"Custom training is optional. Unconfigured or retired learned models do not fail setup. Review scoped usage receipts for each provider attempt and fallback.",
            "retirement":"Erased evidence quarantines owned weights and revokes their serving pointer. Rebuild from a new surviving-data export; deleting rows does not untrain weights."}),
        )
    }
}
