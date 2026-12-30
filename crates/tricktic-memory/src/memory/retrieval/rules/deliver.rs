//! Task-start delivery of owner rules, and an agent's mid-task fetch of the
//! rules of one theme through recall.
use super::data::{self, Filter, Rule};
use super::*;
use crate::memory::providers::rerank::{fits, Budget};
use std::collections::HashMap;
use tokio::time::Instant;

fn task_start(scope: &Scope, q: &Recall, hook: bool, purpose: Purpose) -> bool {
    hook && matches!(purpose, Purpose::Recall)
        && !q.standing_only
        && q.theme.is_none()
        && matches!(scope.scope_type.as_str(), "global_user" | "project")
        && automatic::trigger(q, hook) == Some("task_boundary")
}

/// One private line per eligible task start; a failed write is ignored.
fn diagnose(path: &std::ffi::OsStr, brief: &Value, diagnosis: Option<Value>) {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let line = json!({
        "state": brief["state"],
        "themes": brief["themes"],
        "delivered": brief["items"],
        "diagnosis": diagnosis,
    });
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
    {
        let _ = writeln!(file, "{line}");
    }
}

type Failed = &'static str;

/// The rules step, computed while the lookup runs.
pub(in crate::memory::retrieval) struct Pending {
    outcome: std::result::Result<Picked, Failed>,
    allowance: usize,
    started: Instant,
}

/// The chosen rules, before the receipt id is known.
struct Picked {
    items: Vec<(String, i64)>,
    // Display text and original byte cost, to preserve the hint choice.
    lines: Vec<(String, usize)>,
    other: Vec<String>,
    report: Value,
}

fn display_line(record: &Record, line: String) -> (String, usize) {
    let cost = line.len() + 1;
    let text = super::super::shape::text::compact_correction(record, &line).unwrap_or(line);
    (text, cost)
}

/// Split into the fewest calls that carry them, of equal size: 36 are 18 and
/// 18, not 24 and 12. When even `MAX_RERANK_CALLS` equal ones do not fit, each
/// call takes the next closest rules it can carry, and the last ones stay out.
pub(super) fn even_batches<T>(rules: &[T], fits: impl Fn(&[T]) -> bool) -> Vec<&[T]> {
    let fewest = rules.len().div_ceil(CHUNK).clamp(1, MAX_RERANK_CALLS);
    let even = (fewest..=MAX_RERANK_CALLS)
        .map(|calls| rules.chunks(rules.len().div_ceil(calls).max(1)))
        .find(|batches| batches.clone().all(&fits));
    if let Some(batches) = even {
        return batches.collect();
    }
    let (mut batches, mut rest) = (vec![], rules);
    while !rest.is_empty() && batches.len() < MAX_RERANK_CALLS {
        // A rule too long even alone gets a call of its own and costs no other
        // rule its score.
        let size = (2..=rest.len().min(CHUNK))
            .take_while(|n| fits(&rest[..*n]))
            .last()
            .unwrap_or(1);
        let (batch, later) = rest.split_at(size);
        batches.push(batch);
        rest = later;
    }
    batches
}

impl Picked {
    fn empty(report: Value) -> Self {
        Self {
            items: vec![],
            lines: vec![],
            other: vec![],
            report,
        }
    }

    async fn attach(
        &mut self,
        a: &mut Access,
        q: &Recall,
        receipt: memory_protocol::Uuid,
        extra: &[Ranked],
        allowance: usize,
    ) -> Result<()> {
        // Preserve the best theme matches. The direct candidates also
        // cover corrections with no theme yet and all project rules.
        let split = self.items.len().min(3);
        self.items.splice(
            split..split,
            extra.iter().map(|s| (s.id.clone(), s.revision)),
        );
        let ids: Vec<_> = self.items.iter().map(|(id, _)| id.as_str()).collect();
        let current = data::current(a, q, &ids).await?;
        let reserved = header(Some(&receipt.to_string())).len();
        let limit = if self.report["fallback"] == "lexical" {
            FALLBACK_RULES
        } else {
            MAX_RULES
        };
        let ranked = self.items.drain(..).filter_map(|(id, revision)| {
            current
                .get(&id)
                .filter(|r| r.revision == revision)
                .map(|_| id)
        });
        let lines = fit(ranked, limit, allowance, reserved, |id| {
            let r = &current[id];
            Some(render_line(id, &r.title, &r.summary, &r.content))
        });
        (self.items, self.lines) = lines
            .into_iter()
            .map(|(id, line)| {
                let record = &current[&id];
                ((id, record.revision), display_line(record, line))
            })
            .unzip();
        if !self.items.is_empty() && !data::add_to_receipt(a, receipt, &self.items, "theme").await?
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    fn render(self, recall_id: Option<&str>, allowance: usize) -> Value {
        let mut brief = self.report;
        let mut text = String::new();
        if !self.lines.is_empty() {
            let mut lines = vec![header(recall_id)];
            let used = lines[0].len() + 1 + self.lines.iter().map(|(_, cost)| cost).sum::<usize>();
            lines.extend(self.lines.into_iter().map(|(text, _)| text));
            if let Some(h) = hint(&self.other, allowance.saturating_sub(used)) {
                lines.push(h);
            }
            text = lines.join("\n");
        }
        let fits = text.len() <= allowance;
        let delivered = fits && !text.is_empty();
        brief["state"] = json!(if delivered {
            "delivered"
        } else if !fits {
            "over_allowance"
        } else {
            "silent"
        });
        brief["recall_id"] = json!(recall_id);
        brief["items"] = json!(if delivered {
            self.items
                .iter()
                .map(|(id, revision)| json!({"id": id, "revision": revision}))
                .collect::<Vec<_>>()
        } else {
            vec![]
        });
        brief["allowance"] = json!(allowance);
        if !delivered {
            text.clear();
        }
        brief["bytes"] = json!(text.len());
        brief["text"] = json!(text);
        brief
    }
}

impl Retrieval {
    /// Start the rules step of one task-start lookup, alongside the lookup
    /// itself. `None` when the owner has not turned rules on, the session is
    /// held out, or this is not a task start.
    pub(in crate::memory::retrieval) async fn rules_start(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: &Recall,
        hook: bool,
        purpose: Purpose,
        deadline: Instant,
    ) -> Option<Pending> {
        if !task_start(scope, q, hook, purpose) {
            return None;
        }
        // Project corrections are scoped task memory. Only the global leg
        // uses the owner's theme setting and its additional provider work.
        if scope.scope_type == "project" {
            return Some(Pending {
                outcome: Ok(Picked::empty(json!({"floor":FLOOR}))),
                allowance: corrections::PROJECT_BYTES,
                started: Instant::now(),
            });
        }
        let mut a = self.gate(scope, fence).await.ok()?;
        let setting = data::setting(&mut a).await.ok().flatten()?;
        // A holdout session receives no memory beyond its study's policy.
        let held = crate::memory::quality::causal_ab::suppress(&mut a, q.session_id)
            .await
            .ok()?;
        a.commit().await.ok()?;
        if !setting.enabled || held {
            return None;
        }
        let started = Instant::now();
        let outcome = tokio::time::timeout_at(deadline, self.rules_at_start(scope, fence, q)).await;
        Some(Pending {
            outcome: outcome.unwrap_or(Err("timeout")),
            allowance: setting.max_bytes.min(MAX_BYTES),
            started,
        })
    }

    /// Finish the rules step once the lookup's receipt exists: add the chosen
    /// rules to it, then render. Failures and empty results carry a state
    /// and no text. A failed theme lookup can still use correction scores.
    pub(in crate::memory::retrieval) async fn rules_finish(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: &Recall,
        pending: Pending,
        reply: &Value,
        corrections: &[Ranked],
    ) -> Value {
        let mut picked = match pending.outcome {
            Ok(picked) => picked,
            Err(state) if corrections.is_empty() => {
                return json!({"version":VERSION, "state":state})
            }
            Err(state) => Picked::empty(json!({"theme_failure":state,"floor":FLOOR})),
        };
        if corrections.first().is_some_and(|row| row.rerank.is_none()) {
            picked.report["fallback"] = json!("lexical");
            picked.report["floor"] = json!(corrections::LEXICAL_FLOOR);
        }
        let receipt = reply["recall_id"]
            .as_str()
            .and_then(|r| r.parse::<memory_protocol::Uuid>().ok());
        let mut brief = if picked.items.is_empty() && corrections.is_empty() {
            picked.render(None, pending.allowance)
        } else if let Some(id) = receipt {
            let attached = async {
                let mut a = self.gate(scope, fence).await?;
                if reply["committed_source_revision"] != a.snapshot {
                    return Err(Error::Conflict);
                }
                picked
                    .attach(&mut a, q, id, corrections, pending.allowance)
                    .await?;
                a.commit().await
            }
            .await;
            if attached.is_ok() {
                picked.render(Some(&id.to_string()), pending.allowance)
            } else {
                json!({"state":"denied"})
            }
        } else {
            json!({"state":"no_receipt"})
        };
        brief["version"] = json!(VERSION);
        brief["elapsed_ms"] = json!(pending.started.elapsed().as_millis() as u64);
        let diagnosis = brief.as_object_mut().and_then(|o| o.remove("diagnosis"));
        if let Some(path) = std::env::var_os(DIAGNOSIS_ENV) {
            diagnose(&path, &brief, diagnosis);
        }
        brief
    }

    /// Embed `texts` at once; every one must succeed.
    async fn rule_embeddings(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: &Recall,
        space: &ModelSpace,
        config: i64,
        texts: Vec<String>,
    ) -> std::result::Result<Vec<Vec<f64>>, Failed> {
        let provider = self.provider.clone().ok_or("no_provider")?;
        let reference = memory_protocol::memory::jobs::Reference {
            scope: scope.clone(),
            fence: fence.clone(),
            purpose: memory_protocol::memory::jobs::Purpose::Recall,
            workspace_id: q.workspace_id,
            observation_id: q.observation_id,
            egress_revision: config,
            sources: vec![],
        };
        let mut set = tokio::task::JoinSet::new();
        for (i, text) in texts.into_iter().enumerate() {
            let (p, r, s) = (provider.clone(), reference.clone(), space.clone());
            set.spawn(async move {
                // The engine's order: scoped embeddings, else the provider's own.
                let e = match p.scoped_embeddings() {
                    Some(e) => e
                        .query_embedding_bounded(&r, &s, &text, STAGE_MS)
                        .await
                        .ok(),
                    None => tokio::time::timeout(Duration::from_millis(STAGE_MS), p.embed(&text))
                        .await
                        .ok()
                        .and_then(|e| e.ok()),
                };
                (i, e)
            });
        }
        let mut out: Vec<Option<Vec<f64>>> = vec![None; set.len()];
        while let Some(joined) = set.join_next().await {
            let (i, e) = joined.map_err(|_| "embedding_failed")?;
            let e = e
                .filter(|e| provider::compatible(e, space))
                .ok_or("embedding_failed")?;
            out[i] = Some(e.vector);
        }
        out.into_iter()
            .collect::<Option<Vec<_>>>()
            .ok_or("embedding_failed")
    }

    /// Rank rules against the query, one call per batch: the scoped reranker,
    /// else the provider's own (the engine's order).
    async fn rank_rules(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: &Recall,
        batches: &[&[Rule]],
        budget: Budget,
    ) -> (Vec<(String, f64)>, Value) {
        let mut set = tokio::task::JoinSet::new();
        if let Some(p) = self.provider.clone() {
            for chunk in batches {
                let p = p.clone();
                let (scope, fence, q) = (scope.clone(), fence.clone(), q.clone());
                let refs: Vec<(String, i64)> =
                    chunk.iter().map(|r| (r.id.clone(), r.revision)).collect();
                let docs: Vec<provider::Document> = chunk
                    .iter()
                    .map(|r| provider::Document {
                        id: r.id.clone(),
                        title: r.record.title.clone(),
                        summary: r.record.summary.clone(),
                        content: r.record.content.clone(),
                    })
                    .collect();
                set.spawn(async move {
                    match p.scoped_reranker() {
                        Some(r) => r
                            .rank_bounded(
                                &scope,
                                &fence,
                                &q,
                                &refs,
                                memory_protocol::memory::jobs::Purpose::Recall,
                                budget,
                            )
                            .await
                            .ok()
                            .filter(|o| o.report["applied"] != false)
                            .map(|o| {
                                let scores: Vec<_> =
                                    o.scores.into_iter().map(|s| (s.id, s.score)).collect();
                                (scores, o.report.get("score_mapping").cloned())
                            }),
                        None => tokio::time::timeout(
                            Duration::from_millis(STAGE_MS),
                            p.rerank(&q.query, &docs),
                        )
                        .await
                        .ok()
                        .and_then(|r| r.ok())
                        .map(|v| {
                            let scores = v.into_iter().map(|(id, s)| (id, f64::from(s)));
                            (scores.collect(), None)
                        }),
                    }
                });
            }
        }
        let (mut scores, mut calls, mut failed, mut mapping) = (vec![], 0, 0, None);
        while let Some(joined) = set.join_next().await {
            calls += 1;
            match joined {
                Ok(Some((found, map))) => {
                    scores.extend(found);
                    mapping = mapping.or(map);
                }
                _ => failed += 1,
            }
        }
        // Only the rules sent may come back.
        scores.retain(|(id, _)| batches.iter().any(|b| b.iter().any(|r| r.id == *id)));
        let mut report = json!({"calls":calls,"failed":failed,"scored":scores.len(),"max_calls":MAX_RERANK_CALLS});
        if let Some(mapping) = mapping {
            report["score_mapping"] = mapping;
        }
        (scores, report)
    }

    /// Theme vectors in the binding's space; missing ones are embedded with
    /// the task text and kept, which also tags rules saved before them.
    async fn themes_for_task(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: &Recall,
    ) -> std::result::Result<(Vec<f64>, Vec<(String, Vec<f64>)>, ModelSpace, Value), Failed> {
        let mut a = self.gate(scope, fence).await.map_err(|_| "denied")?;
        let (space, allowed, _, config) = self.config(&mut a).await.map_err(|_| "denied")?;
        let space = space.filter(|_| allowed).ok_or("no_embedding_model")?;
        let key = serde_json::to_value(&space).map_err(|_| "denied")?;
        let stored = data::theme_vectors(&mut a, &key)
            .await
            .map_err(|_| "denied")?;
        a.commit().await.map_err(|_| "denied")?;
        if stored.is_empty() {
            return Err("no_themes");
        }
        let missing: Vec<&Theme> = stored
            .iter()
            .filter(|(_, v)| v.is_none())
            .map(|(t, _)| t)
            .collect();
        let mut texts = vec![q.query.clone()];
        texts.extend(
            missing
                .iter()
                .map(|t| format!("{}: {}", t.name, t.description)),
        );
        let mut vectors = self
            .rule_embeddings(scope, fence, q, &space, config, texts)
            .await?
            .into_iter();
        let task = vectors.next().ok_or("embedding_failed")?;
        let new: Vec<(String, Vec<f64>)> = missing
            .iter()
            .map(|t| t.name.clone())
            .zip(vectors)
            .collect();
        if !new.is_empty() {
            let mut a = self.gate(scope, fence).await.map_err(|_| "denied")?;
            data::store_vectors(&mut a, &key, &new)
                .await
                .map_err(|_| "denied")?;
            a.commit().await.map_err(|_| "denied")?;
        }
        let all = stored
            .into_iter()
            .filter_map(|(t, v)| {
                v.or_else(|| {
                    new.iter()
                        .find(|(n, _)| *n == t.name)
                        .map(|(_, v)| v.clone())
                })
                .map(|v| (t.name, v))
            })
            .collect();
        Ok((task, all, space, key))
    }

    async fn rules_at_start(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: &Recall,
    ) -> std::result::Result<Picked, Failed> {
        let (task, themes, _, key) = self.themes_for_task(scope, fence, q).await?;
        let chosen = task_themes(&task, &themes);
        let ranked_closeness = closeness(&task, &themes);
        let mut a = self.gate(scope, fence).await.map_err(|_| "denied")?;
        let mut rules = data::rules(
            &mut a,
            q,
            Filter {
                themes: &chosen,
                task_start: true,
                task: Some(&task),
                space: &key,
                limit: MAX_RANKED + 1,
            },
        )
        .await
        .map_err(|_| "denied")?;
        // EX-310: the cheaper ranking model reads fewer of the closest rules.
        // The others stay loaded, so a failed ranking falls back as before.
        let limit = match self.provider.as_ref().and_then(|p| p.scoped_reranker()) {
            Some(reranker) => reranker.owner_rule_limit(&mut a).await,
            None => None,
        };
        a.commit().await.map_err(|_| "denied")?;
        let loaded = rules.len();
        rules.truncate(MAX_RANKED);
        let closest = &rules[..rules.len().min(limit.unwrap_or(MAX_RANKED))];
        let revisions: HashMap<_, _> = rules.iter().map(|r| (r.id.as_str(), r.revision)).collect();
        let batches = match limit {
            Some(_) => even_batches(closest, |batch| {
                fits(&q.query, batch.iter().map(|r| &r.record))
            }),
            None => closest.chunks(CHUNK).collect(),
        };
        let window: usize = batches.iter().map(|b| b.len()).sum();
        let cut = loaded - window;
        let (scores, rerank) = self
            .rank_rules(scope, fence, q, &batches, Budget::OWNER_RULES)
            .await;
        let close: Vec<(String, f64)> = ordered_scores(
            &rules
                .iter()
                .filter_map(|r| r.closeness.map(|c| (r.id.clone(), c)))
                .collect::<Vec<_>>(),
        );
        let fallback = !rules.is_empty() && scores.is_empty();
        let (scores, floor) = if fallback {
            let terms = corrections::anchors(&q.query);
            let mut found = ordered_scores(
                &rules
                    .iter()
                    .map(|r| (r.id.clone(), corrections::lexical(&terms, &r.record)))
                    .collect::<Vec<_>>(),
            );
            found.truncate(FALLBACK_RULES);
            (found, corrections::LEXICAL_FLOOR)
        } else {
            (scores, FLOOR)
        };
        let items = ordered_scores(&scores)
            .into_iter()
            .filter(|(_, s)| s.is_finite() && *s >= floor)
            .map(|(id, _)| {
                let revision = revisions[id.as_str()];
                (id, revision)
            })
            .collect();
        Ok(Picked {
            items,
            lines: vec![],
            other: themes
                .iter()
                .map(|(n, _)| n.clone())
                .filter(|n| n != EVERY && !chosen.contains(n))
                .collect(),
            report: json!({
                "themes": chosen,
                "candidates": {"ranked": window, "cut": cut},
                "rerank": rerank,
                "floor": floor,
                "fallback": fallback.then_some("lexical"),
                "diagnosis": {"theme_closeness":ranked_closeness,"ranked":ordered_scores(&scores),
                    "closeness":close,
                    "unscored":window.saturating_sub(scores.len()),"cut":cut},
            }),
        })
    }

    /// Asked recall for the rules of one theme: delivered like any recalled
    /// memory, with its receipt. `?`, an unknown theme, rules turned off or a
    /// project scope return no items, with the theme names where allowed.
    pub(in crate::memory::retrieval) async fn theme_recall(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: Recall,
        hook: bool,
        purpose: Purpose,
    ) -> Result<Value> {
        let theme = q.theme.clone().ok_or(Error::Invalid)?;
        if hook || !matches!(purpose, Purpose::Recall) {
            return Err(Error::Invalid);
        }
        let mut a = self.gate(scope, fence).await?;
        let (space, _, _, config) = self.config(&mut a).await?;
        let global = scope.scope_type == "global_user";
        let on = global && data::setting(&mut a).await?.is_some_and(|s| s.enabled);
        let names: Vec<String> = if on {
            data::vocabulary(&mut a)
                .await?
                .into_iter()
                .map(|t| t.name)
                .collect()
        } else {
            vec![]
        };
        let known = names.contains(&theme);
        let key = serde_json::to_value(&space)?;
        let mut rules = if known {
            data::rules(
                &mut a,
                &q,
                Filter {
                    themes: std::slice::from_ref(&theme),
                    task_start: false,
                    task: None,
                    space: &key,
                    limit: MAX_RANKED + 1,
                },
            )
            .await?
        } else {
            vec![]
        };
        a.commit().await?;
        let mut degraded = None;
        if rules.len() > MAX_RANKED {
            // More than the reranker may see: keep those closest to the question.
            let task = match &space {
                Some(s) => self
                    .rule_embeddings(scope, fence, &q, s, config, vec![q.query.clone()])
                    .await
                    .ok()
                    .and_then(|mut v| v.pop()),
                None => None,
            };
            let mut a = self.gate(scope, fence).await?;
            rules = data::rules(
                &mut a,
                &q,
                Filter {
                    themes: std::slice::from_ref(&theme),
                    task_start: false,
                    task: task.as_deref(),
                    space: &key,
                    limit: MAX_RANKED,
                },
            )
            .await?;
            a.commit().await?;
            if task.is_none() {
                degraded = Some("embedding_failed");
            }
        }
        // An agent asked for this theme: its question is the ranked query, and
        // every rule it may see is ranked, whichever model is selected.
        let batches: Vec<_> = rules.chunks(CHUNK).take(MAX_RERANK_CALLS).collect();
        let (scores, rerank) = self
            .rank_rules(scope, fence, &q, &batches, Budget::PRODUCTION)
            .await;
        let scored: HashMap<String, f64> = scores.into_iter().collect();
        if !rules.is_empty() && scored.is_empty() {
            degraded = Some("rerank_failed");
        }
        rules.sort_by(|x, y| {
            let (sx, sy) = (scored.get(&x.id).copied(), scored.get(&y.id).copied());
            sy.partial_cmp(&sx)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(
                    y.closeness
                        .partial_cmp(&x.closeness)
                        .unwrap_or(std::cmp::Ordering::Equal),
                )
                .then(x.id.cmp(&y.id))
        });
        let a = self.gate(scope, fence).await?;
        let result = SelectionResult {
            corrections: vec![],
            selected: rules
                .iter()
                .map(|r| {
                    let rerank = scored.get(&r.id).map(|s| *s as f32);
                    Ranked {
                        id: r.id.clone(),
                        revision: r.revision,
                        candidate: false,
                        lexical: 0.0,
                        semantic: r.closeness.map(|c| c as f32),
                        rerank,
                        score: rerank.unwrap_or(0.0),
                    }
                })
                .collect(),
            omitted: vec![],
            semantic: false,
            degradation: degraded.map(|d| json!({"stage":"owner_rules","reason":d})),
            reranking: Some(rerank),
            automatic_gate: None,
            deliberate_evidence: None,
            jev: None,
            searched: None,
            snapshot: Snapshot {
                scope: scope.clone(),
                query_digest: super::super::replay::query_digest(&q)?,
                configuration_revision: config,
                source_revision: a.snapshot,
                build: BUILD.into(),
                model_space: space,
                policy: fence.clone(),
            },
        };
        let mut reply = self.deliver(a, &q, result, false, hook, purpose).await?;
        reply["rule_theme"] = json!(theme);
        reply["rule_themes"] = json!(names.iter().filter(|n| *n != EVERY).collect::<Vec<_>>());
        if reply["items"].as_array().is_none_or(Vec::is_empty) {
            reply["empty_reason"] = json!(if !global {
                "owner_rules_are_global"
            } else if !on {
                "owner_rules_off"
            } else if !known {
                "theme_unknown"
            } else {
                "no_rule_for_theme"
            });
        }
        Ok(reply)
    }
}

#[test]
fn correction_preview_preserves_rule_fit_hint_and_receipt() {
    let mut record = crate::memory::domain::tests::record();
    record.metadata = json!({"source":"owner_correction"});
    let words = "Never publish production messages without reviewing explicit owner approval.";
    record.title = format!("Owner correction · {words}");
    record.summary = words.into();
    record.content = format!("{words}\n\nPrevious agent action: Shipped immediately.");
    let line = render_line("m1", &record.title, words, &record.content);
    let receipt = Some("receipt");
    let reserved = header(receipt).len();
    let allowance = reserved + line.len() + 1;
    let ranked = ["m1", "m2"].map(String::from);
    let rows = fit(ranked.into_iter(), MAX_RULES, allowance, reserved, |id| {
        Some(if id == "m1" {
            line.clone()
        } else {
            "- Other (m2)".into()
        })
    });
    assert_eq!(rows.len(), 1);
    let mut picked = Picked::empty(json!({}));
    picked.items = vec![("m1".into(), 7)];
    picked.lines = vec![display_line(&record, rows[0].1.clone())];
    picked.other = vec!["A".into()];
    // The saved bytes could admit the next rule or a hint. Neither changes.
    assert!(hint(&picked.other, line.len() - picked.lines[0].0.len()).is_some());
    let brief = picked.render(receipt, allowance);
    let expected = format!(
        "{}\n- Owner correction: {words} Previous agent action: Shipped immediately. (m1)",
        header(receipt)
    );
    assert_eq!(brief["text"], expected);
    assert_eq!(brief["bytes"], expected.len());
    assert_eq!(brief["items"], json!([{"id":"m1","revision":7}]));
}
