use super::*;
use std::collections::{HashMap, HashSet};
use timing::Stage;

// Request-local reuse only: every attempt reacquires authorization and current
// candidates. A changed configuration cannot reuse an old model result.
struct CachedRanking<T> {
    versions: Vec<(String, i64)>,
    config: i64,
    value: T,
}
#[derive(Default)]
struct AttemptCache {
    /// The caller delivers later and asks for what the selection rests on.
    keep: bool,
    kept: Option<store::Kept>,
    corrections: Vec<Ranked>,
    retryable: bool,
    ranked_corpus_change: bool,
    cached_rank_only: bool,
    jev_attempted: bool,
    transient_failure: bool,
    embedding: Option<(Option<ModelSpace>, i64, provider::Embedding)>,
    failed_embedding: Option<Value>,
    failed_rerank: Option<(Option<Value>, Option<Value>)>,
    scoped_rerank: Option<CachedRanking<crate::memory::providers::rerank::Outcome>>,
    rerank: Option<CachedRanking<Vec<(String, f32)>>>,
    // EX-185: a fresh attempt never asks the chooser twice about the same offer.
    chooser: Option<(Vec<(String, i64)>, super::chooser::Choice)>,
    // EX-185: time added to this lookup while the owner's chooser is on.
    chooser_extra_ms: u64,
    library: Option<std::path::PathBuf>,
}

impl Retrieval {
    pub async fn recall(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: Recall,
        hook: bool,
    ) -> Result<Value> {
        self.recall_for(scope, fence, q, hook, Purpose::Recall)
            .await
    }
    pub async fn recall_for(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: Recall,
        hook: bool,
        purpose: Purpose,
    ) -> Result<Value> {
        // The shared service dispatcher also serves settings on small thread stacks.
        // Keep the retrieval state machine off every caller's stack.
        Box::pin(self.run_recall(scope, fence, q, hook, purpose, None)).await
    }
    /// A recall that also hands out what it rests on. `kept` stays empty when the
    /// reply came from the cache.
    pub(in crate::memory) async fn recall_kept(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: Recall,
        hook: bool,
        kept: Option<&mut Option<store::Kept>>,
    ) -> Result<Value> {
        Box::pin(self.run_recall(scope, fence, q, hook, Purpose::Recall, kept)).await
    }

    async fn run_recall(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: Recall,
        hook: bool,
        purpose: Purpose,
        kept: Option<&mut Option<store::Kept>>,
    ) -> Result<Value> {
        validate(scope, &q)?;
        if q.standing_only && !hook {
            return Err(Error::Invalid);
        }
        if matches!(purpose, Purpose::Evaluation) {
            self.evaluation_guard()?;
        }
        // EX-184: an agent fetches the owner rules of one kind of work.
        if super::rulebook::lookup(scope, &q, hook, purpose) {
            return Box::pin(self.lookup_rulebook(scope, fence, &q, purpose)).await;
        }
        if q.theme.is_some() {
            return Box::pin(self.theme_recall(scope, fence, q, hook, purpose)).await;
        }
        // EX-184: owner rules by theme, computed alongside the lookup and
        // inside the client's wait; they join the lookup's receipt after it.
        let started = tokio::time::Instant::now();
        let rules_deadline = started + Duration::from_millis(lookup_ms(hook) + 500);
        let rules_query = q.clone();
        let rules = self.rules_start(scope, fence, &rules_query, hook, purpose, rules_deadline);
        // EX-185: the owner gave a task start with the chooser on more time,
        // for its model call (owner decision, 21 November 2026).
        let extra = if hook
            && matches!(purpose, Purpose::Recall)
            && scope.scope_type == "project"
            && automatic::skip_reason(&q, hook).is_none()
        {
            // Boxed: the engine's futures are near a debug build's thread stack.
            tokio::time::timeout_at(
                started + Duration::from_millis(lookup_ms(hook) - 100),
                Box::pin(self.chooser_extra(scope, fence)),
            )
            .await
            .map_err(|_| Error::Timeout)?
        } else {
            0
        };
        let lookup = timing::capture(lookup_ms(hook) + extra, async {
            let observation = if matches!(purpose, Purpose::Recall)
                && automatic::skip_reason(&q, hook).is_none()
            {
                Some(
                    tokio::time::timeout_at(
                        started + Duration::from_millis(lookup_ms(hook) - 100),
                        self.observe_start(scope, fence, &q, hook, lookup_ms(hook) + extra),
                    )
                    .await
                    .map_err(|_| Error::Timeout)??,
                )
            } else {
                None
            };
            let mut corrections = Vec::new();
            let timed = tokio::time::timeout_at(
                started + Duration::from_millis(lookup_ms(hook) - 100 + extra),
                async {
                    let mut library = if hook {
                        None
                    } else {
                        repository::location(scope, fence, &q, hook, purpose)
                    };
                    if let Some(path) = &library {
                        if !tokio::fs::try_exists(path).await.unwrap_or(false) {
                            library = None;
                        }
                    }
                    let mut reuse = AttemptCache {
                        library,
                        keep: kept.is_some(),
                        chooser_extra_ms: extra,
                        ..Default::default()
                    };
                    let mut attempt = 1;
                    let mut reply = loop {
                        let result = Box::pin(self.execute(
                            scope,
                            fence,
                            q.clone(),
                            hook,
                            purpose,
                            started,
                            &mut reuse,
                        ))
                        .await;
                        if !matches!(result, Err(Error::Conflict)) || !reuse.retryable {
                            break result?;
                        }
                        match attempt {
                            1 => (),
                            // A second corpus change can arrive while a successful
                            // rerank is in flight. Re-select once under the same
                            // fence and deadline, using only already scored inputs.
                            2 if matches!(purpose, Purpose::Recall)
                                && reuse.ranked_corpus_change =>
                            {
                                reuse.cached_rank_only = true;
                            }
                            _ => break result?,
                        }
                        attempt += 1;
                    };
                    corrections = reuse.corrections;
                    if let Some(kept) = kept {
                        *kept = reuse.kept;
                    }
                    if let Some(path) = &reuse.library {
                        if reply["causal_ab_holdout"] != true {
                            let embedding = reuse.embedding.as_ref().map(|(_, _, e)| e);
                            Box::pin(
                                self.attach_library(path, scope, fence, &q, embedding, &mut reply),
                            )
                            .await?;
                        }
                    }
                    Ok(reply)
                },
            )
            .await;
            let deadline_exhausted = timed.is_err();
            let result = timed.unwrap_or(Err(Error::Timeout));
            Ok::<_, Error>((observation, result, deadline_exhausted, corrections))
        });
        // Boxed: the two futures together are past a debug build's thread stack.
        let ordinary = async {
            let ((captured, timing), rules) = tokio::join!(Box::pin(lookup), Box::pin(rules));
            let (observation, mut result, deadline_exhausted, corrections) = captured?;
            let rules = rules.filter(|_| {
                result
                    .as_ref()
                    .is_ok_and(|r| r["causal_ab_holdout"] != true)
            });
            if let (Ok(reply), Some(pending)) = (result.as_mut(), rules) {
                reply["rules_brief"] = Box::pin(self.rules_finish(
                    scope,
                    fence,
                    &rules_query,
                    pending,
                    reply,
                    &corrections,
                ))
                .await;
            }
            if let Ok(reply) = result.as_mut() {
                self.attach_project_rulebook(scope, fence, &rules_query, hook, purpose, reply)
                    .await;
            }
            Ok::<_, Error>((observation, result, timing, deadline_exhausted))
        };
        let library = self.task_passages(scope, fence, &rules_query, hook, purpose);
        let mut ordinary = Box::pin(ordinary);
        // Never wait for the SQLite search after the ordinary briefing is ready.
        let (finished, passages) = tokio::select! {
            rows = Box::pin(library) => (ordinary.await, rows),
            result = &mut ordinary => (result, None),
        };
        let (observation, mut result, mut timing, deadline_exhausted) = finished?;
        if let (Ok(reply), Some(rows)) = (&mut result, passages) {
            if reply["causal_ab_holdout"] != true {
                if let Ok(Some(admitted)) = tokio::time::timeout_at(
                    rules_deadline.min(tokio::time::Instant::now() + Duration::from_millis(50)),
                    self.admit_task_passages(scope, fence, rows),
                )
                .await
                {
                    reply["task_repo_passages"] = json!(admitted);
                }
            }
        }
        timing["deadline_exhausted"] = json!(deadline_exhausted);
        // EX-187: one stated outcome when the reranker gave no scores, for a
        // task start and an asked recall alike; the observation counts it.
        if let (Ok(reply), true) = (result.as_mut(), observation.is_some()) {
            timing["reliability"] = super::fallback::apply(reply, hook);
        }
        if let Some(id) = observation {
            self.observe_end(id, &result, &timing).await;
        }
        result
    }
    #[allow(clippy::too_many_arguments)]
    async fn execute(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: Recall,
        hook: bool,
        purpose: Purpose,
        started: tokio::time::Instant,
        reuse: &mut AttemptCache,
    ) -> Result<Value> {
        #[cfg(test)]
        let mut profile = super::profile::Timeline::new("engine");
        // A busy indexer can advance the snapshot again during recovery.
        // Admit the original fence before reselecting, and keep that
        // transaction through candidate readmission.
        // The normal first attempt leaves writers free during the SQL scan.
        let stable_selection =
            std::mem::take(&mut reuse.retryable) && matches!(purpose, Purpose::Recall);
        reuse.ranked_corpus_change = false;
        reuse.kept = None;
        timing::attempt();
        let snapshot_started = tokio::time::Instant::now();
        timing::checkpoint(Stage::Authorization).await;
        let mut a =
            timing::measure(timing::Detail::EngineAdmission, self.gate(scope, fence)).await?;
        let (space, allowed, cloud, config) = self.config(&mut a).await?;
        #[cfg(test)]
        profile.mark("authorization_configuration");
        if hook
            && matches!(purpose, Purpose::Recall)
            && (q.standing_only
                || crate::memory::quality::causal_ab::suppress(&mut a, q.session_id).await?)
        {
            let result = SelectionResult {
                corrections: vec![],
                selected: vec![],
                omitted: vec![],
                semantic: false,
                degradation: None,
                reranking: None,
                automatic_gate: None,
                deliberate_evidence: None,
                jev: None,
                searched: None,
                snapshot: Snapshot {
                    scope: scope.clone(),
                    query_digest: super::replay::query_digest(&q)?,
                    configuration_revision: config,
                    source_revision: a.snapshot,
                    build: BUILD.into(),
                    model_space: space,
                    policy: fence.clone(),
                },
            };
            let mut reply = self.deliver(a, &q, result, false, hook, purpose).await?;
            reply["empty_reason"] = json!("causal_ab_holdout");
            reply["causal_ab_holdout"] = json!(true);
            return Ok(reply);
        }
        if let Some(reason) = automatic::skip_reason(&q, hook) {
            let result = SelectionResult {
                corrections: vec![],
                selected: vec![],
                omitted: vec![],
                semantic: false,
                degradation: None,
                reranking: None,
                automatic_gate: Some(json!({"policy":automatic::POLICY,
                    "trigger_policy":automatic::TRIGGER_POLICY, "skip_reason":reason,
                    "considered":0,"accepted":0})),
                deliberate_evidence: None,
                jev: None,
                searched: None,
                snapshot: Snapshot {
                    scope: scope.clone(),
                    query_digest: super::replay::query_digest(&q)?,
                    configuration_revision: config,
                    source_revision: a.snapshot,
                    build: BUILD.into(),
                    model_space: space,
                    policy: fence.clone(),
                },
            };
            let mut reply = self.deliver(a, &q, result, false, hook, purpose).await?;
            reply["empty_reason"] = json!("automatic_skipped");
            reply["skip_reason"] = json!(reason);
            return Ok(reply);
        }
        let selector = self.provider.as_ref().and_then(|p| p.jev_selector());
        let jev_settings = if selector.is_some() {
            Some(
                crate::memory::providers::jev::Selector::settings(&mut a)
                    .await
                    .map_err(|_| Error::Unavailable)?,
            )
        } else {
            None
        };
        let jev_active = jev_settings
            .as_ref()
            .is_some_and(|s| s.config.mode != memory_protocol::memory::providers::jev::Mode::Off);
        if reuse.cached_rank_only && jev_active {
            return Err(Error::Conflict);
        }
        timing::checkpoint(Stage::SelectionCache).await;
        let mut snapshot = a.snapshot;
        // EX-185: the owner's task-start chooser; a cached selection made
        // without it is never served with it, or the other way round.
        let chooser_on = hook
            && matches!(purpose, Purpose::Recall)
            && !jev_active
            && Box::pin(super::chooser::enabled(&mut a)).await?;
        let mut key = format!(
            "{}:{hook}:{chooser_on}",
            Self::cache_key(scope, fence, &q, snapshot, config, &space)?
        );
        if reuse.library.is_none() && !jev_active && !matches!(purpose, Purpose::Evaluation) {
            if let Some(mut cached) = Self::cached(&mut a, &key).await? {
                timing::cache(false, true);
                reuse.corrections = std::mem::take(&mut cached.corrections);
                return self.deliver(a, &q, cached, true, hook, purpose).await;
            }
        }
        timing::cache(false, false);
        // Obtain the query vector before scanning candidates. The authorized
        // query below already returns lexical and semantic legs together; an
        // earlier lexical scan consumed embedding's budget and repeated work.
        a.commit().await?;
        let provider = self
            .provider
            .as_ref()
            .filter(|p| allowed && (!p.cloud() || cloud) && Some(p.space()) == space);
        let mut degradation = Some(degraded("embedding", "backend_unavailable", false));
        #[cfg(test)]
        profile.mark("selection_cache");
        let mut embedding = None;
        let embedding_ms = lookup_ms(hook)
            .saturating_sub(DELIVERY_MS)
            .saturating_sub(started.elapsed().as_millis() as u64)
            .min(STAGE_MS);
        timing::checkpoint(Stage::Embedding).await;
        let embedding_started = tokio::time::Instant::now();
        let mut attempted_embedding = false;
        if let Some(failure) = &reuse.failed_embedding {
            degradation = Some(failure.clone());
        } else if let Some((_, _, cached)) = reuse.embedding.as_ref().filter(|(s, c, _)| {
            *s == space
                && *c == config
                && provider.is_some()
                && self
                    .provider
                    .as_ref()
                    .is_none_or(|p| p.scoped_embeddings().is_none())
        }) {
            embedding = Some(cached.clone());
            degradation = None;
        } else if let Some((providers, space)) = self
            .provider
            .as_ref()
            .and_then(|p| p.scoped_embeddings())
            .zip(space.as_ref())
            .filter(|_| allowed)
        {
            attempted_embedding = true;
            let reference = memory_protocol::memory::jobs::Reference {
                scope: scope.clone(),
                fence: fence.clone(),
                purpose: if matches!(purpose, Purpose::Recall) {
                    memory_protocol::memory::jobs::Purpose::Recall
                } else {
                    memory_protocol::memory::jobs::Purpose::Replay
                },
                workspace_id: q.workspace_id,
                observation_id: q.observation_id,
                egress_revision: config,
                sources: vec![],
            };
            match providers
                .query_embedding_for_lookup(
                    &reference,
                    space,
                    &q.query,
                    embedding_ms,
                    reuse.cached_rank_only,
                )
                .await
            {
                Ok(e) if provider::compatible(&e, space) => {
                    embedding = Some(e);
                    degradation = None;
                }
                _ if reuse.cached_rank_only => return Err(Error::Conflict),
                Err(e) => {
                    degradation = Some(degraded("embedding", provider_reason(&e), false));
                }
                Ok(_) => {
                    degradation = Some(degraded("embedding", "invalid_output", false));
                }
            }
        } else if let Some(p) = provider {
            if reuse.cached_rank_only {
                return Err(Error::Conflict);
            }
            attempted_embedding = true;
            timing::mark(Stage::EmbeddingDispatch);
            match tokio::time::timeout(Duration::from_millis(embedding_ms), p.embed(&q.query)).await
            {
                Ok(Ok(e)) if space.as_ref().is_some_and(|s| provider::compatible(&e, s)) => {
                    embedding = Some(e);
                    degradation = None;
                }
                Err(_) => {
                    timing::timeout();
                    degradation = Some(degraded("embedding", "latency_budget_exceeded", false))
                }
                _ => {}
            }
        }
        if attempted_embedding && embedding.is_none() {
            reuse.transient_failure = true;
            // Retain a failed stage for this lookup only. A snapshot refresh
            // must not retry an uncertain/billed dispatch under a new effect.
            if let Some(detail) = degradation.as_mut() {
                detail["budget_ms"] = json!(embedding_ms);
            }
            reuse.failed_embedding = degradation.clone();
        }
        if let Some(value) = &embedding {
            reuse.embedding = Some((space.clone(), config, value.clone()));
        }
        #[cfg(test)]
        profile.mark("query_embedding");
        timing::checkpoint(Stage::Readmission).await;
        let mut a = if stable_selection {
            self.gate(scope, fence).await?
        } else {
            self.selection_gate(scope, fence).await?
        };
        if self.config(&mut a).await? != (space.clone(), allowed, cloud, config) {
            reuse.retryable = true;
            timing::transition(timing::Change::Model, snapshot_started);
            return Err(Error::Conflict);
        }
        // A query embedding contains no corpus data. Select both ranking legs
        // once, from the current authorized snapshot after the provider wait.
        let changed = a.snapshot != snapshot;
        if changed {
            timing::transition(timing::Change::Corpus, snapshot_started);
            snapshot = a.snapshot;
            key = format!(
                "{}:{hook}:{chooser_on}",
                Self::cache_key(scope, fence, &q, snapshot, config, &space)?
            );
        }
        let embedding_elapsed = embedding_started.elapsed().as_secs_f64() * 1000.0;
        let candidates_started = tokio::time::Instant::now();
        #[cfg(test)]
        profile.mark("readmission");
        // EX-175: an asked lookup records the same per-candidate evidence
        // under the same owner switches, window and slot budget.
        let collect_evidence = matches!(purpose, Purpose::Recall)
            && if hook {
                diagnostics::eligible(&mut a, &q).await?
            } else {
                diagnostics::deliberate_eligible(&mut a, &q).await?
            };
        let (records, mut causal_counts) = self
            .candidates_with_evidence(&mut a, &q, embedding.as_ref(), collect_evidence)
            .await?;
        timing::checkpoint(Stage::CandidateReadmission).await;
        if stable_selection {
            a.recheck().await?;
        } else {
            a = self.selection_finish(a, scope, fence).await?;
        }
        // A write in this project moved the number. That alone repeats nothing:
        // only a change of a candidate or a new correction does (EX-295).
        let mut basis = store::Basis {
            snapshot,
            searched: snapshot,
            vector: embedding.clone(),
            ranked: None,
        };
        if !self
            .carries(&mut a, &q, purpose, &records, &mut basis)
            .await?
        {
            reuse.retryable = true;
            return Err(Error::Conflict);
        }
        if self.config(&mut a).await? != (space.clone(), allowed, cloud, config) {
            reuse.retryable = true;
            timing::transition(timing::Change::Model, snapshot_started);
            return Err(Error::Conflict);
        }
        let candidates_elapsed = candidates_started.elapsed().as_secs_f64() * 1000.0;
        timing::checkpoint(Stage::Fusion).await;
        let fusion_started = tokio::time::Instant::now();
        #[cfg(test)]
        profile.mark("candidates_and_hydration");
        let mut scores: Vec<Ranked> = records
            .iter()
            .map(|(r, s)| Ranked {
                id: r.id.clone(),
                revision: r.revision,
                candidate: false,
                lexical: rank::memory_text_relevance_score(
                    &q.query, &r.title, &r.summary, &r.content,
                ),
                semantic: *s,
                rerank: None,
                score: 0.0,
            })
            .collect();
        // RRF fusion preserves independently ranked lexical and semantic legs.
        let mut lexical: Vec<_> = scores
            .iter()
            .filter(|s| s.lexical > 0.0)
            .map(|s| (s.id.clone(), s.lexical))
            .collect();
        lexical.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        let mut semantic: Vec<_> = scores
            .iter()
            .filter_map(|s| s.semantic.map(|v| (s.id.clone(), v)))
            .collect();
        semantic.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        let mut fused = HashMap::<String, f32>::new();
        for leg in [&lexical, &semantic] {
            for (i, (id, _)) in leg.iter().enumerate() {
                *fused.entry(id.clone()).or_default() += 1.0 / (61.0 + i as f32);
            }
        }
        let at = q
            .as_of
            .as_deref()
            .map(timestamp)
            .transpose()?
            .unwrap_or_else(OffsetDateTime::now_utc);
        for (record, _) in &records {
            if let Some(value) = fused.get_mut(&record.id) {
                *value *= rank::policy_multiplier(record, at);
            }
        }
        scores.sort_by(|x, y| {
            fused
                .get(&y.id)
                .unwrap_or(&0.0)
                .total_cmp(fused.get(&x.id).unwrap_or(&0.0))
                .then(x.id.cmp(&y.id))
        });
        let relations: HashMap<_, _> = records
            .iter()
            .map(|(r, _)| (r.id.clone(), identifiers::match_for(&q, r)))
            .collect();
        if hook {
            // EX-170: the reranker sees only the first candidates. Fusion alone
            // put the most similar memory at place 31 to 74 for a task text, so
            // a task start alternates best-by-similarity and best-by-fusion.
            let fusion_order: Vec<String> = scores.iter().map(|s| s.id.clone()).collect();
            let place = automatic::shortlist(&semantic, &fusion_order);
            scores.sort_by_key(|s| place[&s.id]);
        }
        scores.sort_by_key(|s| std::cmp::Reverse(relations[&s.id]));
        let hybrid_ids: Option<Vec<_>> = matches!(purpose, Purpose::Evaluation)
            .then(|| scores.iter().map(|s| s.id.clone()).collect());
        let mut candidate_trace = (collect_evidence && diagnostics::candidates_enabled())
            .then(|| diagnostics::CandidateTrace::new(scope, &q, &scores, &lexical, &semantic));
        let fusion_elapsed = fusion_started.elapsed().as_secs_f64() * 1000.0;
        // Decide before semantic and automatic rejection, over original,
        // authorized records. Release all state locks while the provider waits.
        let mut jev_attempt = if jev_active {
            Some(jev::Attempt::prepare(
                jev_settings.clone().unwrap(),
                &records,
                &scores,
                &q,
                scope,
            ))
        } else {
            None
        };
        if let Some(attempt) = jev_attempt.as_mut() {
            let deadline = started + Duration::from_millis(lookup_ms(hook) - DELIVERY_MS);
            if attempt.ids.is_empty() || reuse.jev_attempted {
                attempt.report.state = "fallback".into();
                attempt.report.fallback = Some(
                    if reuse.jev_attempted {
                        "already_attempted"
                    } else {
                        "no_safe_bounded_candidates"
                    }
                    .into(),
                );
            } else {
                reuse.jev_attempted = true;
                a.commit().await?;
                let outcome = selector
                    .as_ref()
                    .unwrap()
                    .select(scope, fence, &q, &attempt.settings, &attempt.ids, deadline)
                    .await;
                attempt.finish(outcome);
                a = self.gate(scope, fence).await?;
                if !self
                    .carries(&mut a, &q, purpose, &records, &mut basis)
                    .await?
                    || self.config(&mut a).await? != (space.clone(), allowed, cloud, config)
                    || crate::memory::providers::jev::Selector::settings(&mut a)
                        .await
                        .map_err(|_| Error::Unavailable)?
                        != attempt.settings
                {
                    // A billed/unknown selector call is never retried, even if
                    // another stage normally refreshes a changed snapshot.
                    return Err(Error::Conflict);
                }
            }
        }
        // Deliberate admission and budgets use the same baseline on success
        // and outage. Reranking orders only the delivered items (shape.rs).
        let baseline_order: HashMap<_, _> = scores
            .iter()
            .enumerate()
            .map(|(i, s)| (s.id.clone(), i))
            .collect();
        timing::checkpoint(Stage::Rerank).await;
        let rerank_started = tokio::time::Instant::now();
        let weights: HashMap<_, _> = records
            .iter()
            .map(|(r, _)| (r.id.clone(), rank::confidence_weight(r)))
            .collect();
        let weight = |id: &str| weights.get(id).copied().unwrap_or(1.0);
        #[cfg(test)]
        profile.mark("fusion_identifier_policy");
        let rerank_ms = lookup_ms(hook)
            .saturating_sub(DELIVERY_MS)
            .saturating_sub(started.elapsed().as_millis() as u64)
            .min(STAGE_MS);
        let wants_rerank = q.rerank.as_ref().is_none_or(|r| r["enabled"] != false);
        // Scoped reranking also decides relevance: a lone candidate can be rejected.
        let can_rerank = !scores.is_empty()
            && (scores.len() >= 2
                || self
                    .provider
                    .as_ref()
                    .is_some_and(|p| p.scoped_reranker().is_some()));
        // EX-170: a task start trusts only the configured reranker's verdict.
        let reranker_expected = wants_rerank
            && can_rerank
            && self
                .provider
                .as_ref()
                .is_some_and(|p| p.scoped_reranker().is_some());
        let rerank_attempted = wants_rerank
            && rerank_ms > 0
            && reuse.failed_rerank.is_none()
            && can_rerank
            && provider.is_some();
        if wants_rerank
            && rerank_ms == 0
            && can_rerank
            && degradation.is_none()
            && reuse.failed_rerank.is_none()
        {
            reuse.transient_failure = true;
            degradation = Some(degraded(
                "rerank",
                "latency_budget_exceeded",
                embedding.is_some(),
            ));
        }
        let reused_rerank_failure = reuse.failed_rerank.is_some();
        let wants_rerank = wants_rerank && rerank_ms > 0 && !reused_rerank_failure;
        let mut reranking = None;
        if let Some((failure, report)) = &reuse.failed_rerank {
            if degradation.is_none() {
                degradation = failure.clone();
            }
            reranking = report.clone();
        }
        let mut calibrated_threshold = None;
        if let Some(reranker) = self
            .provider
            .as_ref()
            .and_then(|p| p.scoped_reranker())
            .filter(|_| wants_rerank && can_rerank)
        {
            let ids = automatic::rerank_window(&scores, &semantic, &relations, hook);
            let cached = if let Some(cached) = reuse
                .scoped_rerank
                .as_ref()
                .filter(|cached| cached.versions == ids && cached.config == config)
            {
                if reranker
                    .reusable(&mut a, &q, &cached.value)
                    .await
                    .unwrap_or(false)
                {
                    Some(cached.value.clone())
                } else {
                    None
                }
            } else {
                None
            };
            let rerank_purpose = if matches!(purpose, Purpose::Recall) {
                memory_protocol::memory::jobs::Purpose::Recall
            } else {
                memory_protocol::memory::jobs::Purpose::Replay
            };
            let reply = if let Some(cached) = cached {
                // Reuse was verified inside this transaction. Keep its snapshot
                // through delivery when there is no external wait.
                timing::checkpoint(Stage::PostRerankAuthorization).await;
                a.recheck().await?;
                Ok(cached)
            } else if reuse.cached_rank_only {
                return Err(Error::Conflict);
            } else {
                a.commit().await?;
                // EX-215: a task start asks the reranker the task itself as
                // a question; candidates, floors and places are unchanged.
                let asked = hook
                    .then(|| super::focus::task_question(&q.query))
                    .flatten()
                    .map(|query| Recall { query, ..q.clone() });
                // Boxed: inline, the reranker's state made this step overflow
                // a 2 MiB worker stack in debug builds (EX-217).
                let reply = Box::pin(reranker.rank_bounded(
                    scope,
                    fence,
                    asked.as_ref().unwrap_or(&q),
                    &ids,
                    rerank_purpose,
                    crate::memory::providers::rerank::Budget::for_lookup(rerank_ms, hook),
                ))
                .await
                .map(|mut outcome| {
                    if asked.is_some() {
                        outcome.report["query"] = json!(super::focus::POLICY);
                    }
                    outcome
                });
                timing::checkpoint(Stage::PostRerankAuthorization).await;
                a = self.gate(scope, fence).await?;
                reply
            };
            if let Ok(value) = &reply {
                reuse.scoped_rerank = Some(CachedRanking {
                    versions: ids,
                    config,
                    value: value.clone(),
                });
                // A reply without scores leaves the order as it was.
                basis.ranked = (value.report["applied"] == true).then(|| value.clone());
            }
            let corpus_changed = !self
                .carries(&mut a, &q, purpose, &records, &mut basis)
                .await?;
            let model_changed =
                self.config(&mut a).await? != (space.clone(), allowed, cloud, config);
            let refresh_needed = corpus_changed || model_changed;
            if model_changed {
                timing::transition(timing::Change::Model, snapshot_started);
            }
            match reply {
                Ok(outcome) => {
                    if outcome.report["applied"] == false {
                        reuse.transient_failure |= outcome.report["attempts"]
                            .as_array()
                            .is_some_and(|attempts| {
                                attempts.iter().any(|v| !v["failure"].is_null())
                            });
                    }
                    if outcome.report["applied"] == false && degradation.is_none() {
                        let reason = outcome.report["attempts"].as_array().and_then(|attempts| {
                            attempts
                                .iter()
                                .rev()
                                .find_map(|v| v["failure"]["class"].as_str())
                        });
                        if let Some(reason) = reason {
                            degradation = Some(degraded(
                                "rerank",
                                if reason == "timeout" {
                                    "latency_budget_exceeded"
                                } else {
                                    reason
                                },
                                embedding.is_some(),
                            ));
                        }
                    }
                    calibrated_threshold = outcome.threshold;
                    reranking = Some(outcome.report);
                    for value in outcome.scores {
                        if let Some(s) = scores.iter_mut().find(|s| s.id == value.id) {
                            s.rerank = Some(value.score as f32);
                        }
                    }
                    // Scored candidates first, best first; unscored fusion
                    // candidates keep their original order and existing
                    // abstention policy (a stable sort).
                    scores.sort_by(|a, b| match (a.rerank, b.rerank) {
                        (Some(x), Some(y)) => (y * weight(&b.id))
                            .total_cmp(&(x * weight(&a.id)))
                            .then(a.id.cmp(&b.id)),
                        (Some(_), None) => std::cmp::Ordering::Less,
                        (None, Some(_)) => std::cmp::Ordering::Greater,
                        (None, None) => std::cmp::Ordering::Equal,
                    });
                }
                Err(e) => {
                    reuse.transient_failure = true;
                    if degradation.is_none() {
                        degradation =
                            Some(degraded("rerank", provider_reason(&e), embedding.is_some()));
                    }
                    reranking = Some(
                        json!({"applied":false,"active":"deterministic","message":"Reranking was unavailable. Recall kept its deterministic fusion order."}),
                    );
                }
            }
            if refresh_needed {
                reuse.retryable = true;
                let scored = scores.iter().any(|s| s.rerank.is_some());
                reuse.ranked_corpus_change =
                    scored && corpus_changed && !model_changed && !jev_active;
                if !scored {
                    remember_rerank_failure(reuse, &mut degradation, &reranking, rerank_ms);
                }
                return Err(Error::Conflict);
            }
        } else if let Some(p) = provider.filter(|_| wants_rerank && scores.len() >= 2) {
            let ids: HashSet<_> = scores.iter().take(50).map(|s| s.id.as_str()).collect();
            let mut remaining = 40000usize;
            let docs: Vec<_> = records
                .iter()
                .filter(|(r, _)| ids.contains(r.id.as_str()))
                .map(|(r, _)| {
                    let mut text = |s: &str| {
                        let v: String = s.chars().take(remaining.min(4000)).collect();
                        remaining -= v.chars().count();
                        v
                    };
                    provider::Document {
                        id: r.id.clone(),
                        title: text(&format!(
                            "Identifier match: {}\n{}",
                            relations[&r.id].label(),
                            r.title
                        )),
                        summary: text(&r.summary),
                        content: text(&r.content),
                    }
                })
                .collect();
            let versions = scores
                .iter()
                .map(|s| (s.id.clone(), s.revision))
                .collect::<Vec<_>>();
            let reply = if let Some(cached) = reuse
                .rerank
                .as_ref()
                .filter(|cached| cached.versions == versions && cached.config == config)
            {
                timing::checkpoint(Stage::PostRerankAuthorization).await;
                a.recheck().await?;
                Ok(Ok(cached.value.clone()))
            } else if reuse.cached_rank_only {
                return Err(Error::Conflict);
            } else {
                a.commit().await?;
                timing::mark(Stage::RerankDispatch);
                let reply = tokio::time::timeout(
                    Duration::from_millis(rerank_ms),
                    p.rerank(&q.query, &docs),
                )
                .await
                .inspect_err(|_| timing::timeout());
                timing::checkpoint(Stage::PostRerankAuthorization).await;
                a = self.gate(scope, fence).await?;
                reply
            };
            if let Ok(Ok(values)) = &reply {
                if valid_scores(values, &docs) {
                    reuse.rerank = Some(CachedRanking {
                        versions,
                        config,
                        value: values.clone(),
                    });
                }
            }
            let corpus_changed = !self
                .carries(&mut a, &q, purpose, &records, &mut basis)
                .await?;
            let model_changed =
                self.config(&mut a).await? != (space.clone(), allowed, cloud, config);
            let refresh_needed = corpus_changed || model_changed;
            if model_changed {
                timing::transition(timing::Change::Model, snapshot_started);
            }
            match reply {
                Ok(Ok(values)) if valid_scores(&values, &docs) => {
                    for (id, value) in values {
                        if let Some(s) = scores.iter_mut().find(|s| s.id == id) {
                            s.rerank = Some(value);
                        }
                    }
                    let ordered =
                        |s: &Ranked| s.rerank.map_or(f32::NEG_INFINITY, |v| v * weight(&s.id));
                    scores.sort_by(|x, y| ordered(y).total_cmp(&ordered(x)).then(x.id.cmp(&y.id)));
                }
                Err(_) => {
                    reuse.transient_failure = true;
                    degradation = Some(degraded(
                        "rerank",
                        "latency_budget_exceeded",
                        embedding.is_some(),
                    ))
                }
                _ => {
                    reuse.transient_failure = true;
                    degradation = Some(degraded(
                        "rerank",
                        "backend_unavailable",
                        embedding.is_some(),
                    ))
                }
            }
            if refresh_needed {
                reuse.retryable = true;
                let scored = scores.iter().any(|s| s.rerank.is_some());
                reuse.ranked_corpus_change =
                    scored && corpus_changed && !model_changed && !jev_active;
                if !scored {
                    remember_rerank_failure(reuse, &mut degradation, &reranking, rerank_ms);
                }
                return Err(Error::Conflict);
            }
        }
        if reuse.cached_rank_only && !scores.iter().any(|s| s.rerank.is_some()) {
            return Err(Error::Conflict);
        }
        if wants_rerank && can_rerank && !scores.iter().any(|s| s.rerank.is_some()) {
            remember_rerank_failure(reuse, &mut degradation, &reranking, rerank_ms);
        }
        if hook {
            scores.sort_by_key(|s| std::cmp::Reverse(relations[&s.id]));
        }
        let reranked_ids: Option<Vec<_>> = (matches!(purpose, Purpose::Evaluation)
            && scores.iter().any(|s| s.rerank.is_some()))
        .then(|| scores.iter().map(|s| s.id.clone()).collect());
        if !hook {
            scores.sort_by_key(|s| baseline_order[&s.id]);
            if let Some(report) = reranking.as_mut() {
                // EX-183: the selection below gives half the budget to scored memories.
                report["recall_policy"] = json!(if scores.iter().any(|s| s.rerank.is_some()) {
                    "reranked_half_budget_deliberate/v2"
                } else {
                    "order_only_deliberate/v1"
                });
            }
        }
        let rerank_elapsed = rerank_started.elapsed().as_secs_f64() * 1000.0;
        if let Some(counts) = causal_counts.as_mut() {
            counts["lexical_scored"] = json!(lexical.len());
            counts["vector_scored"] = json!(semantic.len());
            counts["fusion"] = json!(scores.len());
            counts["rerank_scored"] = json!(scores.iter().filter(|s| s.rerank.is_some()).count());
        }
        timing::checkpoint(Stage::RelevanceSelection).await;
        let selection_started = tokio::time::Instant::now();
        #[cfg(test)]
        profile.mark("reranking");
        let calibration = rank::space_calibration(space.as_ref().map(|s| s.model.as_str()));
        let threshold = q
            .relevance_threshold
            .or(q.budget.relevance_threshold)
            .unwrap_or(calibration.threshold);
        let mut selected = Vec::new();
        let mut omitted = Vec::new();
        let mut all_scores = Vec::new();
        for mut s in scores {
            let leg = lexical
                .iter()
                .position(|(id, _)| id == &s.id)
                .map(|i| 1.0 / (61.0 + i as f32));
            let rescue = rank::memory_retrieval_relevance_score(None, leg, None);
            let provider_score = hook
                && self
                    .provider
                    .as_ref()
                    .is_some_and(|p| p.scoped_reranker().is_some())
                && reranking.is_some();
            let calibrated_score = provider_score
                .then_some(calibrated_threshold.zip(s.rerank))
                .flatten();
            // A task start applies its own floors to the reranker's score in
            // the gate below; the operating point here is for asked recall.
            let calibrated_accepts =
                calibrated_score.is_none_or(|(threshold, score)| hook || score >= threshold as f32);
            s.score = if provider_score && calibrated_threshold.is_some() && s.rerank.is_some() {
                s.rerank.unwrap_or(0.0)
            } else if embedding.is_some() {
                let compatible = if provider_score || !hook {
                    None
                } else {
                    s.rerank
                };
                rank::memory_abstention_score_with(
                    calibration.noise_floor,
                    s.semantic,
                    rescue,
                    compatible,
                    compatible.is_some(),
                )
                .unwrap_or(0.0)
            } else {
                rank::normalize_memory_text_relevance_score(s.lexical)
            };
            let cutoff = if provider_score && s.rerank.is_some() && calibrated_threshold.is_some() {
                calibrated_threshold.unwrap_or(1.0) as f32
            } else if embedding.is_some() {
                threshold
            } else {
                rank::DEGRADED_LEXICAL_RELEVANCE_THRESHOLD
            };
            if calibrated_score.is_none()
                && relations[&s.id] == identifiers::MemoryIdentifierMatch::Exact
            {
                s.score = 1.0;
            }
            if let Some((r, _)) = records.iter().find(|(r, _)| r.id == s.id) {
                if r.extensions.get("authoritative_feedback") == Some(&json!(true)) {
                    s.score = crate::memory::feedback::policy::memory_judged_relevance_score(
                        s.score,
                        r.extensions
                            .get("usefulness_score")
                            .and_then(Value::as_f64)
                            .unwrap_or(0.0),
                    );
                }
            }
            // Automatic delivery keeps calibrated rejection. Deliberate recall
            // uses the same semantic/lexical admission for every row, regardless
            // of whether the reranker answered or scored that row.
            let lexical_kept = calibration.keep_lexical
                && calibrated_score.is_none()
                && embedding.is_some()
                && rank::normalize_memory_text_relevance_score(s.lexical)
                    >= rank::DEGRADED_LEXICAL_RELEVANCE_THRESHOLD;
            if let Some(trace) = candidate_trace.as_mut() {
                trace.relevance(
                    &s,
                    cutoff,
                    if calibrated_score.is_some() {
                        "provider_rerank"
                    } else if embedding.is_some() {
                        "semantic_lexical"
                    } else {
                        "lexical"
                    },
                );
            }
            all_scores.push(s.clone());
            let task_start_scored = hook && calibrated_score.is_some();
            let admitted =
                calibrated_accepts && (s.score >= cutoff || lexical_kept || task_start_scored);
            if let Some(trace) = candidate_trace.as_mut().filter(|_| !hook) {
                trace.deliberate(&s, admitted);
            }
            if admitted {
                selected.push(s)
            } else {
                omitted.push(s)
            }
        }
        let by_rerank = hook && calibration.rerank_order && calibrated_threshold.is_none();
        selected.sort_by(|a, b| {
            relations[&b.id]
                .cmp(&relations[&a.id])
                .then_with(|| {
                    if by_rerank {
                        b.rerank
                            .unwrap_or(f32::NEG_INFINITY)
                            .total_cmp(&a.rerank.unwrap_or(f32::NEG_INFINITY))
                    } else {
                        std::cmp::Ordering::Equal
                    }
                })
                .then_with(|| b.score.total_cmp(&a.score))
        });
        if embedding.is_none() && (!hook || calibrated_threshold.is_none()) {
            let candidates = records
                .iter()
                .map(|(r, _)| super::lexical::Candidate {
                    id: &r.id,
                    revision: r.revision,
                    title: &r.title,
                    summary: &r.summary,
                    content: &r.content,
                    policy_multiplier: rank::policy_multiplier(r, at),
                    fts_rank: r
                        .extensions
                        .get("fts_rank")
                        .and_then(Value::as_f64)
                        .map(|v| v as f32),
                    authoritative_feedback: (r.extensions.get("authoritative_feedback")
                        == Some(&json!(true)))
                    .then(|| {
                        r.extensions
                            .get("usefulness_score")
                            .and_then(Value::as_f64)
                            .unwrap_or(0.0)
                    }),
                })
                .collect::<Vec<_>>();
            selected = super::lexical::select(&q.query, &candidates, hook)
                .into_iter()
                .map(|s| Ranked {
                    id: s.id.into(),
                    revision: s.revision,
                    candidate: false,
                    lexical: s.score,
                    semantic: None,
                    rerank: if hook {
                        None
                    } else {
                        all_scores
                            .iter()
                            .find(|row| row.id == s.id)
                            .and_then(|row| row.rerank)
                    },
                    score: s.score,
                })
                .collect();
        }
        if !hook {
            // EX-183: half of the item budget keeps this order (relevance, an
            // exact identifier match first); when the reranker answered, the other
            // half goes to the memories it scored best among the rest, then the
            // rest in this order. Before, the whole budget followed this order and
            // the reranker only sorted what was already in, so a corrected memory it
            // scored high was cut by the budget. Handing it the whole budget instead
            // crowded out right answers this order had (replayed on the
            // 20 November benchmark's recorded candidates: +2 cases, none lost,
            // with 3 to 6 of the 8 places kept). A reranker that does not answer
            // scores nothing, so the order stays exactly as before.
            let keep = q.budget.max_items.unwrap_or(8) / 2;
            if selected.len() > keep && selected.iter().any(|s| s.rerank.is_some()) {
                let mut rest = selected.split_off(keep);
                rest.sort_by(|a, b| {
                    relations[&b.id].cmp(&relations[&a.id]).then_with(|| {
                        match (a.rerank, b.rerank) {
                            (Some(x), Some(y)) => y.total_cmp(&x),
                            (Some(_), None) => std::cmp::Ordering::Less,
                            (None, Some(_)) => std::cmp::Ordering::Greater,
                            (None, None) => std::cmp::Ordering::Equal,
                        }
                    })
                });
                selected.extend(rest);
            }
        }
        let legacy_superseded = super::evidence::superseded(&selected, &records);
        let legacy_selected = if jev_active {
            selected
                .iter()
                .filter(|s| !legacy_superseded.contains(&s.id))
                .cloned()
                .collect::<Vec<_>>()
        } else {
            vec![]
        };
        if let Some(attempt) = jev_attempt.as_ref() {
            attempt.apply(&mut selected, &mut omitted, &all_scores);
        }
        let superseded = if jev_attempt.as_ref().is_some_and(|a| a.overrides()) {
            super::evidence::superseded(&all_scores, &records)
        } else {
            legacy_superseded
        };
        let (kept, withheld): (Vec<_>, Vec<_>) = selected.into_iter().partition(|s| {
            !superseded.contains(&s.id)
                && !records
                    .iter()
                    .any(|(r, _)| r.id == s.id && evidence::contradicted(r))
        });
        selected = kept;
        omitted.extend(withheld);
        // Automatic injection never admits low-tier candidates or lexical rescue
        // without the independently calibrated precision gate.
        #[cfg(test)]
        profile.mark("relevance_selection");
        // Diversify admitted facts before reserving a review-candidate slot:
        // truncating first could discard a distinct fact behind duplicates.
        // The automatic precision gate below still rejects ineligible facts.
        super::diversity::order(&mut selected, &records);
        selected.sort_by_key(|s| std::cmp::Reverse(relations.get(&s.id).copied()));
        #[cfg(test)]
        profile.mark("diversity");
        timing::checkpoint(Stage::AutomaticGate).await;
        let mut automatic_gate = None;
        let mut deliberate_evidence = None;
        if hook {
            let cutoffs = automatic::calibrated_with_evidence(
                &mut a,
                &space,
                &automatic::retrieval_space(&space, embedding.is_some(), reranking.as_ref()),
                collect_evidence,
            )
            .await?;
            if let Some(attempt) = jev_attempt.as_mut() {
                attempt.report.legacy_selected = legacy_selected
                    .iter()
                    .filter(|s| {
                        records
                            .iter()
                            .find(|(r, _)| r.id == s.id)
                            .is_some_and(|(r, _)| {
                                cutoffs.rejection(r, &q, scope, s.score).is_none()
                            })
                    })
                    .map(|s| s.id.clone())
                    .collect();
            }
            let mut reasons = serde_json::Map::new();
            let considered = selected.len();
            let reranker = automatic::reranker_state(
                reranker_expected,
                reranking.as_ref(),
                all_scores.iter().any(|s| s.rerank.is_some()),
            );
            // EX-185: candidates only the score floor rejected or kept.
            let mut floor_only = std::collections::HashSet::new();
            let (kept, rejected): (Vec<_>, Vec<_>) = selected.into_iter().partition(|s| {
                let mut by_floor = false;
                let reason = records.iter().find(|(r, _)| r.id == s.id).map_or(
                    Some("record_unavailable"),
                    |(r, _)| {
                        // EX-203: without scores, a memory close in meaning still passes.
                        if jev_attempt.as_ref().is_some_and(|j| j.retained(&s.id))
                            || reranker.fallback(
                                scope.scope_type == "global_user",
                                s.semantic,
                                automatic::foreign(r, &q, scope),
                            )
                        {
                            None
                        } else {
                            let scored = calibrated_threshold
                                .zip(s.rerank)
                                .filter(|_| !automatic::foreign(r, &q, scope));
                            reranker
                                .rejection(s.rerank.is_some())
                                .or_else(|| match scored {
                                    Some((point, score)) => {
                                        by_floor = true;
                                        automatic::reranked_rejection(
                                            scope.scope_type == "global_user",
                                            score,
                                            s.semantic,
                                            point as f32,
                                        )
                                    }
                                    None => cutoffs.rejection(r, &q, scope, s.score),
                                })
                        }
                    },
                );
                if let Some(reason) = reason {
                    let count = reasons.get(reason).and_then(Value::as_u64).unwrap_or(0);
                    reasons.insert(reason.into(), json!(count + 1));
                }
                if let Some(trace) = candidate_trace.as_mut() {
                    trace.automatic(s, reason);
                }
                if by_floor {
                    floor_only.insert(s.id.clone());
                }
                reason.is_none()
            });
            let (mut kept, mut rejected) = (kept, rejected);
            // The bounded selector, when configured, already limits what it keeps.
            let capped = if jev_attempt.is_some() {
                vec![]
            } else if reranker == automatic::Reranker::Failed {
                automatic::cap_to(&mut kept, automatic::FALLBACK_ITEMS, |s| {
                    s.semantic.unwrap_or(f32::NEG_INFINITY)
                })
            } else {
                automatic::cap(&mut kept, |s| s.score)
            };
            if !capped.is_empty() {
                reasons.insert("fixed_top_items".into(), json!(capped.len()));
                if let Some(trace) = candidate_trace.as_mut() {
                    for s in &capped {
                        trace.automatic(s, Some("fixed_top_items"));
                    }
                }
                rejected.extend(capped);
            }
            let mut rule = automatic::RULE;
            // Fill only spare places after the normal cap. The owner chooser and
            // the bounded selector retain exclusive control of their offers.
            if let Some(point) = calibrated_threshold.filter(|_| {
                scope.scope_type == "project"
                    && automatic::trigger(&q, hook) == Some("task_boundary")
                    && reranker == automatic::Reranker::Scored
                    && !chooser_on
                    && !jev_active
            }) {
                rule = automatic::agreement::RULE;
                let original = kept.len();
                automatic::agreement::fill(&mut kept, &mut rejected, &floor_only, point as f32);
                if kept.len() > original {
                    let remaining = rejected
                        .iter()
                        .filter(|s| floor_only.contains(&s.id))
                        .count();
                    if remaining == 0 {
                        reasons.remove("fixed_floor");
                    } else {
                        reasons.insert("fixed_floor".into(), json!(remaining));
                    }
                    if let Some(trace) = candidate_trace.as_mut() {
                        for s in &kept[original..] {
                            trace.automatic(s, None);
                        }
                    }
                }
            }
            // EX-185 (d): the owner's chooser picks among the floor's candidates.
            let mut chooser_report = Value::Null;
            if chooser_on && !floor_only.is_empty() {
                let mut offered: Vec<Ranked> = kept
                    .iter()
                    .chain(rejected.iter())
                    .filter(|s| floor_only.contains(&s.id) && s.rerank.is_some())
                    .cloned()
                    .collect();
                offered.sort_by(|x, y| {
                    y.rerank
                        .unwrap_or(0.0)
                        .total_cmp(&x.rerank.unwrap_or(0.0))
                        .then(x.id.cmp(&y.id))
                });
                offered.truncate(super::chooser::OFFERED);
                let ids: Vec<(String, i64)> =
                    offered.iter().map(|s| (s.id.clone(), s.revision)).collect();
                let asked = std::time::Instant::now();
                let choice = match reuse.chooser.as_ref().filter(|(v, _)| *v == ids) {
                    Some((_, choice)) => choice.clone(),
                    None if reuse.cached_rank_only => return Err(Error::Conflict),
                    None => {
                        a.commit().await?;
                        let deadline = started
                            + Duration::from_millis(super::chooser::call_cutoff_ms(
                                reuse.chooser_extra_ms,
                            ));
                        let choice =
                            Box::pin(self.choose(scope, fence, &q, &ids, cloud, deadline)).await;
                        reuse.chooser = Some((ids.clone(), choice.clone()));
                        // Off/erasure during the call wins: re-admit before delivery.
                        a = self.gate(scope, fence).await?;
                        if !self
                            .carries(&mut a, &q, purpose, &records, &mut basis)
                            .await?
                            || self.config(&mut a).await? != (space.clone(), allowed, cloud, config)
                        {
                            reuse.retryable = true;
                            return Err(Error::Conflict);
                        }
                        choice
                    }
                };
                if matches!(choice, super::chooser::Choice::Fallback { .. }) {
                    // A late or failed call never becomes a cached selection.
                    reuse.transient_failure = true;
                }
                let picked: Vec<String> = match &choice {
                    super::chooser::Choice::Chosen(ids) => ids.clone(),
                    super::chooser::Choice::Abstained => vec![],
                    super::chooser::Choice::Fallback { .. } => {
                        kept.iter().map(|s| s.id.clone()).collect()
                    }
                };
                if !matches!(choice, super::chooser::Choice::Fallback { .. }) {
                    rule = super::chooser::RULE;
                    let mut all: Vec<Ranked> = kept.drain(..).chain(rejected.drain(..)).collect();
                    let (mut chosen, others): (Vec<_>, Vec<_>) =
                        all.drain(..).partition(|s| picked.contains(&s.id));
                    chosen.sort_by_key(|s| picked.iter().position(|id| id == &s.id));
                    for s in &others {
                        if floor_only.contains(&s.id) {
                            if let Some(trace) = candidate_trace.as_mut() {
                                trace.automatic(s, Some("not_chosen"));
                            }
                        }
                    }
                    if let Some(trace) = candidate_trace.as_mut() {
                        for s in &chosen {
                            trace.automatic(s, None);
                        }
                    }
                    let not_chosen = others.iter().filter(|s| floor_only.contains(&s.id)).count();
                    reasons.insert("not_chosen".into(), json!(not_chosen));
                    kept = chosen;
                    rejected = others;
                }
                chooser_report = json!({"rule":super::chooser::RULE,"state":choice.state(),
                    "offered":ids.len(),"chosen":kept.len(),
                    "reason":match &choice { super::chooser::Choice::Fallback { reason, .. } => Some(*reason), _ => None },
                    "ms":asked.elapsed().as_millis() as u64});
                if let super::chooser::Choice::Fallback {
                    effect_id: Some(id),
                    ..
                } = choice
                {
                    chooser_report["effect_id"] = json!(id);
                }
            }
            automatic_gate = Some(json!({"policy":automatic::POLICY,"considered":considered,
                "chooser":chooser_report,
                "rule":rule,"reranker":reranker.label(),"floors":[automatic::FIXED_FLOORS.0,automatic::FIXED_FLOORS.1],
                "reranked_floors":automatic::reranked_floors(calibrated_threshold.map(|v| v as f32)),
                "project_strong_agreement":calibrated_threshold.map(|point| json!({
                    "similarity":automatic::FALLBACK_SIMILARITY,"floor":point as f32*automatic::STRONG_AGREEMENT})),
                "max_items":if reranker == automatic::Reranker::Failed {automatic::FALLBACK_ITEMS} else {automatic::MAX_ITEMS},
                "fallback":(reranker == automatic::Reranker::Failed).then(|| json!({"rule":automatic::FALLBACK_RULE,
                    "similarity":[automatic::FALLBACK_SIMILARITY,automatic::FALLBACK_GLOBAL_SIMILARITY],
                    "admitted":kept.len()})),
                "trigger_policy":automatic::TRIGGER_POLICY,
                "accepted":kept.len(),"rejections":reasons,"semantic":embedding.is_some(),
                "prior_relevance_omissions":omitted.len(),"review_exclusions":null}));
            if let Some(mut counts) = causal_counts {
                counts["relevance_and_supersession_passed"] = json!(considered);
                counts["automatic_passed"] = json!(kept.len());
                automatic_gate.as_mut().unwrap()["causal_evidence"] = json!({
                    "version":"memory.retrieval-causality/v1","stages":counts,
                    "serving_fit":cutoffs.evidence,
                    "eligible_semantic_truth":null,
                    "corpus_population":"authorized_sql_prefilter_before_operational_hydration"});
                if let Some(trace) = candidate_trace {
                    automatic_gate.as_mut().unwrap()["causal_evidence"]["candidates"] = trace
                        .finish(&automatic::retrieval_space(
                            &space,
                            embedding.is_some(),
                            reranking.as_ref(),
                        ));
                }
            }
            selected = kept;
            omitted.extend(rejected);
        } else {
            if let Some(trace) = candidate_trace.take() {
                let reranker = automatic::reranker_state(
                    reranker_expected,
                    reranking.as_ref(),
                    all_scores.iter().any(|s| s.rerank.is_some()),
                );
                deliberate_evidence = Some(json!({
                "version":"memory.deliberate-candidates/v1",
                "reranker":reranker.label(),
                "rerank_threshold":calibrated_threshold,
                "recall_policy":reranking.as_ref().map(|r| r["recall_policy"].clone()),
                "stages":causal_counts.take(),
                "candidates":trace.finish(&automatic::retrieval_space(
                    &space,
                    embedding.is_some(),
                    reranking.as_ref(),
                ))}));
            }
            if let Some(attempt) = jev_attempt.as_mut() {
                attempt.report.legacy_selected =
                    legacy_selected.iter().map(|s| s.id.clone()).collect();
            }
            let candidates = self.low_tier(&mut a, &q).await?;
            let limit = q.budget.max_items.unwrap_or(8);
            if !candidates.is_empty() && limit > 1 && selected.len() >= limit {
                selected.truncate(limit - 1);
            }
            selected.extend(candidates);
        }
        #[cfg(test)]
        profile.mark("automatic_calibration_or_low_tier");
        if let Some(detail) = degradation.as_mut() {
            if detail["stage"] == "embedding" {
                if reuse.failed_embedding.is_none() {
                    detail["budget_ms"] = json!(embedding_ms);
                }
            } else if !reused_rerank_failure {
                detail["budget_ms"] = json!(rerank_ms);
            }
        }
        if let Some(attempt) = jev_attempt.as_mut() {
            // Independent comparison uses unchanged signals/cutoffs; this is
            // mechanical diagnostic evidence, not model-efficacy validation.
            attempt.report.remaining_latency_ms = (lookup_ms(hook) - DELIVERY_MS)
                .saturating_sub(started.elapsed().as_millis() as u64);
        }
        if let Some(attempt) = jev_attempt.as_ref().filter(|a| a.report.state == "decided") {
            crate::memory::providers::jev::Selector::current(&mut a, &attempt.settings)
                .await
                .map_err(|_| Error::Conflict)?;
        }
        let corrections = if matches!(purpose, Purpose::Recall)
            && automatic::trigger(&q, hook) == Some("task_boundary")
            && jev_attempt.is_none()
            && !chooser_on
        {
            rules::rank_corrections(scope, &q, &all_scores, &records, &superseded)
        } else {
            vec![]
        };
        let mut result = SelectionResult {
            corrections,
            jev: jev_attempt.map(|a| a.report),
            selected,
            omitted,
            automatic_gate,
            deliberate_evidence,
            semantic: embedding.is_some(),
            degradation,
            reranking,
            searched: (basis.searched != basis.snapshot).then_some(basis.searched),
            snapshot: Snapshot {
                scope: scope.clone(),
                query_digest: super::replay::query_digest(&q)?,
                configuration_revision: config,
                source_revision: basis.snapshot,
                build: BUILD.into(),
                model_space: space,
                policy: fence.clone(),
            },
        };
        // Failed dispatches remain memoized for this lookup, but never become
        // a cross-request selection hit that hides a recovered provider.
        if reuse.library.is_none()
            && !jev_active
            && !matches!(purpose, Purpose::Evaluation)
            && !reuse.transient_failure
            // The key names the new snapshot, whose new memories it never saw.
            && basis.searched == basis.snapshot
        {
            timing::checkpoint(Stage::CacheWrite).await;
            Self::cache(&mut a, &key, &result).await?;
        }
        let selection_elapsed = selection_started.elapsed().as_secs_f64() * 1000.0;
        let delivery_started = tokio::time::Instant::now();
        #[cfg(test)]
        profile.mark("selection_cache_write");
        reuse.corrections = std::mem::take(&mut result.corrections);
        reuse.kept = reuse.keep.then(|| store::Kept {
            q: q.clone(),
            records: records.clone(),
            basis: basis.clone(),
        });
        let delivered = self.deliver(a, &q, result, false, hook, purpose).await;
        #[cfg(test)]
        {
            profile.mark("final_hydration_delivery");
            profile.end(delivered.is_ok());
        }
        let mut reply = delivered?;
        if matches!(purpose, Purpose::Evaluation) {
            reply["evaluation_trace"] = json!({
                "format_version":"memory.pipeline-trace/v1",
                "lexical":lexical.iter().map(|(id,_)| id).collect::<Vec<_>>(),
                "semantic":embedding.as_ref().map(|_| semantic.iter().map(|(id,_)| id).collect::<Vec<_>>()),
                "hybrid":hybrid_ids,"reranked":reranked_ids,
                "delivered":reply["memory_item_ids"],
                "latency_ms":{"embedding":attempted_embedding.then_some(embedding_elapsed),"candidates":candidates_elapsed,
                    "fusion":fusion_elapsed,"rerank":rerank_attempted.then_some(rerank_elapsed),"selection":selection_elapsed,
                    "delivery":delivery_started.elapsed().as_secs_f64()*1000.0,
                    "total":started.elapsed().as_secs_f64()*1000.0}
            });
        }
        Ok(reply)
    }
}
fn remember_rerank_failure(
    reuse: &mut AttemptCache,
    degradation: &mut Option<Value>,
    report: &Option<Value>,
    budget_ms: u64,
) {
    if let Some(detail) = degradation.as_mut().filter(|v| v["stage"] == "rerank") {
        detail["budget_ms"] = json!(budget_ms);
    }
    reuse.failed_rerank = Some((degradation.clone(), report.clone()));
}
fn valid_scores(values: &[(String, f32)], docs: &[provider::Document]) -> bool {
    values.len() == docs.len()
        && values
            .iter()
            .all(|(id, s)| s.is_finite() && docs.iter().any(|d| &d.id == id))
        && values
            .iter()
            .map(|(id, _)| id)
            .collect::<HashSet<_>>()
            .len()
            == values.len()
}
fn provider_reason(e: &crate::memory::providers::registry::Error) -> &'static str {
    use crate::memory::providers::registry::Error as E;
    match e {
        E::Timeout => "latency_budget_exceeded",
        E::Quota => "rate_limited",
        E::Busy => "busy",
        E::Response => "invalid_output",
        E::Denied => "policy_denied",
        E::Cancelled => "cancelled",
        E::Conflict => "configuration_changed",
        E::NotFound => "credentials",
        E::Invalid => "invalid_request",
        E::Unknown => "transport_unknown",
        _ => "provider_unavailable",
    }
}
fn degraded(stage: &str, reason: &str, semantic: bool) -> Value {
    json!({"stage":stage,"reason":reason,"budget_ms":STAGE_MS,"fallback_retriever":if semantic{"postgres_pgvector_hybrid_v1"}else{"postgres_lexical_degraded_v1"}})
}
pub(super) fn validate(scope: &Scope, q: &Recall) -> Result<()> {
    if q.query.trim().is_empty()
        || q.query.chars().count() > 4000
        || q.scopes.len() > 20
        || q.project_context.as_ref().is_some_and(|v| v.len() > 200)
        || q.instruction_fingerprints.len() > 512
        || q.instruction_fingerprints.iter().any(|v| {
            v.len() != 64
                || !v
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
        || q.query_source.as_ref().is_some_and(|v| v.len() > 64)
        || q.theme
            .as_ref()
            .is_some_and(|t| t != "?" && !rules::valid_name(t))
        || q.budget.max_items.is_some_and(|n| n == 0 || n > 100)
        || q.budget.max_chars.is_some_and(|n| n == 0 || n > 40000)
        || q.budget.max_tokens.is_some_and(|n| n == 0 || n > 16000)
        || q.relevance_threshold
            .or(q.budget.relevance_threshold)
            .is_some_and(|n| !n.is_finite() || !(0.0..=1.0).contains(&n))
    {
        return Err(Error::Invalid);
    }
    if q.scopes
        .iter()
        .chain(q.scope.iter())
        .any(|s| s.scope_type != scope.scope_type || s.id != scope.upstream_project_id)
        || q.allowed_sensitivities
            .iter()
            .any(|s| !scope.sensitivities.contains(s))
    {
        return Err(Error::Denied);
    }
    if q.include_historical_workspaces
        && scope.actor_kind != memory_protocol::memory::ActorKind::Owner
    {
        return Err(Error::Denied);
    }
    Ok(())
}

// Test-only recorded-provider entry. The public evaluation API continues to
// reject scoped providers: they can persist usage receipts. This helper is
// compiled only for tests against owned fixtures with local recorded adapters;
// normal source, policy, erasure and provider admission still run in execute.
#[cfg(test)]
impl Retrieval {
    pub(crate) async fn recorded_fixture_evaluate(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: Recall,
    ) -> Result<Value> {
        assert!(self.store.context().fixture());
        assert!(self.provider.as_ref().is_none_or(|p| !p.cloud()));
        validate(scope, &q)?;
        if q.standing_only {
            return Err(Error::Invalid);
        }
        if q.as_of.is_none()
            || q.budget.max_items.is_none_or(|n| n > 50)
            || q.budget.max_tokens.is_none_or(|n| n > 16000)
        {
            return Err(Error::Invalid);
        }
        let started = tokio::time::Instant::now();
        tokio::time::timeout_at(started + Duration::from_millis(ASKED_MS - 100), async {
            let mut reuse = AttemptCache::default();
            let first = self
                .execute(
                    scope,
                    fence,
                    q.clone(),
                    false,
                    Purpose::Evaluation,
                    started,
                    &mut reuse,
                )
                .await;
            if matches!(first, Err(Error::Conflict)) && reuse.retryable {
                self.execute(
                    scope,
                    fence,
                    q,
                    false,
                    Purpose::Evaluation,
                    started,
                    &mut reuse,
                )
                .await
            } else {
                first
            }
        })
        .await
        .unwrap_or(Err(Error::Timeout))
    }
}
