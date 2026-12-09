//! Task-start delivery of owner rules, and an agent's mid-task fetch of the
//! rules of one theme through recall.
use super::data::{self, Filter, Rule};
use super::*;
use std::collections::HashMap;
use tokio::time::Instant;

fn task_start(scope: &Scope, q: &Recall, hook: bool, purpose: Purpose) -> bool {
    hook && matches!(purpose, Purpose::Recall)
        && !q.standing_only
        && q.theme.is_none()
        && scope.scope_type == "global_user"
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
    lines: Vec<String>,
    other: Vec<String>,
    report: Value,
}

impl Picked {
    fn render(self, recall_id: Option<&str>, allowance: usize) -> Value {
        let mut brief = self.report;
        let mut text = String::new();
        if !self.lines.is_empty() {
            let mut lines = vec![header(recall_id)];
            lines.extend(self.lines);
            let used: usize = lines.iter().map(|l| l.len() + 1).sum();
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
    /// held out, or this is not a global task start.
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
        let outcome =
            tokio::time::timeout_at(deadline, self.rules_at_start(scope, fence, q, &setting)).await;
        Some(Pending {
            outcome: outcome.unwrap_or(Err("timeout")),
            allowance: setting.max_bytes.min(MAX_BYTES),
            started,
        })
    }

    /// Finish the rules step once the lookup's receipt exists: add the chosen
    /// rules to it, then render. Failures and empty results carry a state
    /// and no text. Without reranker scores the closest rules are delivered
    /// (`fallback`), never every rule of the themes.
    pub(in crate::memory::retrieval) async fn rules_finish(
        &self,
        scope: &Scope,
        fence: &Fence,
        pending: Pending,
        reply: &Value,
    ) -> Value {
        let mut brief = match pending.outcome {
            Err(state) => json!({"state": state}),
            Ok(picked) => {
                let receipt = reply["recall_id"]
                    .as_str()
                    .and_then(|r| r.parse::<memory_protocol::Uuid>().ok());
                let mut recall_id = None;
                if let (Some(receipt), false) = (receipt, picked.lines.is_empty()) {
                    if let Ok(mut a) = self.gate(scope, fence).await {
                        if let Ok(true) = data::add_to_receipt(&mut a, receipt, &picked.items).await
                        {
                            if a.commit().await.is_ok() {
                                recall_id = Some(receipt.to_string());
                            }
                        }
                    }
                }
                picked.render(recall_id.as_deref(), pending.allowance)
            }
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

    /// Rank rules against the query, at most `MAX_RERANK_CALLS` calls: the
    /// scoped reranker, else the provider's own (the engine's order).
    async fn rank_rules(
        &self,
        scope: &Scope,
        fence: &Fence,
        q: &Recall,
        rules: &[Rule],
    ) -> (Vec<(String, f64)>, Value) {
        let mut set = tokio::task::JoinSet::new();
        if let Some(p) = self.provider.clone() {
            for chunk in rules.chunks(CHUNK).take(MAX_RERANK_CALLS) {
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
                                crate::memory::providers::rerank::Budget::PRODUCTION,
                            )
                            .await
                            .ok()
                            .filter(|o| o.report["applied"] != false)
                            .map(|o| {
                                o.scores
                                    .into_iter()
                                    .map(|s| (s.id, s.score))
                                    .collect::<Vec<_>>()
                            }),
                        None => tokio::time::timeout(
                            Duration::from_millis(STAGE_MS),
                            p.rerank(&q.query, &docs),
                        )
                        .await
                        .ok()
                        .and_then(|r| r.ok())
                        .map(|v| v.into_iter().map(|(id, s)| (id, f64::from(s))).collect()),
                    }
                });
            }
        }
        let (mut scores, mut calls, mut failed) = (vec![], 0, 0);
        while let Some(joined) = set.join_next().await {
            calls += 1;
            match joined {
                Ok(Some(found)) => scores.extend(found),
                _ => failed += 1,
            }
        }
        // Only the rules sent may come back.
        scores.retain(|(id, _)| rules.iter().any(|r| r.id == *id));
        let report = json!({"calls":calls,"failed":failed,"scored":scores.len(),"max_calls":MAX_RERANK_CALLS});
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
        setting: &Setting,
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
        a.commit().await.map_err(|_| "denied")?;
        let cut = rules.len().saturating_sub(MAX_RANKED);
        rules.truncate(MAX_RANKED);
        let by_id: HashMap<String, Rule> =
            rules.iter().map(|r| (r.id.clone(), r.clone())).collect();
        let to_rank: Vec<(String, i64)> =
            rules.iter().map(|r| (r.id.clone(), r.revision)).collect();
        let (scores, rerank) = self.rank_rules(scope, fence, q, &rules).await;
        let close: Vec<(String, f64)> = ordered_scores(
            &rules
                .iter()
                .filter_map(|r| r.closeness.map(|c| (r.id.clone(), c)))
                .collect::<Vec<_>>(),
        );
        // EX-203: without the model's scores, the rules of the task's themes
        // closest in meaning to the task still arrive, fewer and above a bar.
        let fallback = !to_rank.is_empty() && scores.is_empty();
        let (scores, floor) = if fallback {
            let mut found = close.clone();
            found.truncate(FALLBACK_RULES);
            (found, FALLBACK_CLOSENESS)
        } else {
            (scores, FLOOR)
        };
        if fallback && scores.is_empty() {
            return Err("rerank_failed");
        }
        // Room for the longer header, the one that names the receipt.
        let reserved = header(Some(&memory_protocol::Uuid::nil().to_string())).len() + 1;
        let allowance = setting.max_bytes.min(MAX_BYTES);
        let lines = choose(&scores, floor, allowance, reserved, |id| {
            by_id
                .get(id)
                .map(|r| render_line(id, &r.record.title, &r.record.summary, &r.record.content))
        });
        Ok(Picked {
            items: lines
                .iter()
                .map(|(id, _)| (id.clone(), by_id[id].revision))
                .collect(),
            lines: lines.into_iter().map(|(_, l)| l).collect(),
            other: themes
                .iter()
                .map(|(n, _)| n.clone())
                .filter(|n| n != EVERY && !chosen.contains(n))
                .collect(),
            report: json!({
                "themes": chosen,
                "candidates": {"ranked": to_rank.len(), "cut": cut},
                "rerank": rerank,
                "floor": floor,
                "fallback": fallback.then_some("closeness"),
                "diagnosis": {"theme_closeness":ranked_closeness,"ranked":ordered_scores(&scores),
                    "closeness":close,
                    "unscored":to_rank.len().saturating_sub(scores.len()),"cut":cut},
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
        let mut a = self.query_gate(scope, fence, &q, hook, purpose).await?;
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
        let to_rank: Vec<(String, i64)> =
            rules.iter().map(|r| (r.id.clone(), r.revision)).collect();
        let (scores, rerank) = self.rank_rules(scope, fence, &q, &rules).await;
        let scored: HashMap<String, f64> = scores.into_iter().collect();
        if !to_rank.is_empty() && scored.is_empty() {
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
        let a = self.query_gate(scope, fence, &q, hook, purpose).await?;
        let result = SelectionResult {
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
