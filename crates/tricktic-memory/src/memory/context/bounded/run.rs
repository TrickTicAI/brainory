use super::*;
impl Context {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn bounded_run(
        &self,
        worker: &Worker,
        s: &Scope,
        f: &Fence,
        q: &ComposeRequest,
        query: &str,
        direct: &Value,
        counts: &mut Counts,
    ) -> Result<Contribution> {
        let model = worker.model(s, f).await?;
        counts.enter("direct_reads");
        let mut known = BTreeMap::<String, tools::Evidence>::new();
        let mut a = self.gate(s, f).await?;
        for id in direct["items"]
            .as_array()
            .ok_or(Error::Invalid)?
            .iter()
            .take(6)
            .filter_map(|v| v["id"].as_str())
        {
            if let Ok(e) = tools::read(&mut a, q, id, 0).await {
                known.insert(id.into(), e);
            }
        }
        a.commit().await?;
        let mut last = json!({"state":"direct_evidence_insufficient_or_conflicting"});
        let mut queries = vec![query.to_string()];
        for _ in 0..5 {
            counts.enter("prepare");
            let mut a = self.gate(s, f).await?;
            state::current(&mut a, q).await?;
            let mut refs = Vec::new();
            for e in known.values() {
                refs.extend(e.sources.clone());
            }
            sources::validate(&mut a, &refs, q).await?;
            let workspace = sources::workspace(
                &mut a,
                q.source_id.ok_or(Error::Invalid)?,
                q.observation_id.ok_or(Error::Invalid)?,
            )
            .await?
            .0
            .workspace_id;
            let reference = Reference {
                scope: s.clone(),
                fence: f.clone(),
                purpose: Purpose::Recall,
                egress_revision: 0,
                workspace_id: Some(workspace),
                observation_id: q.observation_id,
                sources: refs,
            };
            a.commit().await?;
            let evidence = json!({"task":query,"records":known.values().map(|e| json!({"id":e.record.id,"revision":e.record.revision,"content":tools::excerpt(&e.record),"authority":e.record.source_authority,"confidence":e.record.confidence})).collect::<Vec<_>>(),"result":last});
            let input = json!(Request::new(GenerationMode::BoundedRecall, evidence));
            // Bytes upper-bound tokens, including repeated input and all output.
            counts.bytes +=
                generation::bounded_recall_input_bytes(&input).map_err(|_| Error::Invalid)?;
            if counts.bytes + 4096 > 24000 {
                return Err(Error::Invalid);
            }
            generation::request(&input).map_err(|_| Error::Invalid)?;
            counts.calls += 1;
            counts.enter("model_call");
            let permit = Permit {
                reference: &reference,
                effect_id: Uuid::new_v4(),
                internal: true,
            };
            let expected_task = {
                let a = self.gate(s, f).await?;
                state::identity(&a, q)?
            };
            let cancellation = async {
                let mut interval = tokio::time::interval(Duration::from_millis(50));
                loop {
                    interval.tick().await;
                    let current: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_bounded_sessions WHERE tenant_id=$1 AND actor_id=$2 AND session_id=$3 AND task_mac=$4)")
                        .bind(s.tenant_id).bind(s.actor_id).bind(q.session_id).bind(&expected_task).fetch_one(self.store.context().pool()).await?;
                    if !current {
                        return Err::<Value, Error>(Error::Conflict);
                    }
                }
            };
            let output = tokio::select! {
                value = model.call(&permit, GenerationMode::BoundedRecall.surface().key(), &input) => value.map_err(|e| { counts.failure = Some(format!("{e:?}")); Error::Unavailable })?,
                value = cancellation => value?,
            };
            counts.enter("action");
            let reply = json!({"output":output["output"]});
            let output_bytes = serde_json::to_vec(&reply)?.len();
            if output_bytes > 4096 {
                return Err(Error::Invalid);
            }
            counts.bytes += output_bytes;
            if counts.bytes > 24000 {
                return Err(Error::Invalid);
            }
            generation::response(&input, &reply).map_err(|_| Error::Invalid)?;
            let action: Action = serde_json::from_value(reply["output"].clone())?;
            let mut a = self.gate(s, f).await?;
            state::current(&mut a, q).await?;
            sources::validate(&mut a, &reference.sources, q).await?;
            match action.action.as_str() {
                "search"
                    if action.id.is_empty()
                        && action.relation.is_empty()
                        && action.ids.is_empty() =>
                {
                    if counts.searches >= 2
                        || action.query.trim().is_empty()
                        || tools::unsafe_text(&action.query)
                        || queries.contains(&action.query)
                    {
                        return Err(Error::Invalid);
                    }
                    a.commit().await?;
                    counts.searches += 1;
                    queries.push(action.query.clone());
                    let result = self
                        .retrieval
                        .recall_for(
                            s,
                            f,
                            Recall {
                                session_id: q.session_id,
                                query: action.query,
                                workspace_id: Some(workspace),
                                observation_id: q.observation_id,
                                allowed_sensitivities: q.allowed_sensitivities.clone(),
                                budget: Budget {
                                    max_items: Some(6),
                                    max_chars: Some(6000),
                                    max_tokens: Some(1500),
                                    relevance_threshold: Some(0.0),
                                },
                                ..Default::default()
                            },
                            // This is a scoped researcher tool lookup, not an
                            // independent automatic injection. Final extractive
                            // evidence and shared composition enforce delivery.
                            false,
                            crate::memory::retrieval::Purpose::Recall,
                        )
                        .await?;
                    counts
                        .search_reports
                        .push(json!({"recall_id":result["recall_id"],
                        "jev":result["jev_selector"],"degradation":result["degradation"],
                        "count":result["items"].as_array().map_or(0,Vec::len)}));
                    counts.revisions.push((
                        result["snapshot"]["source_revision"].as_i64(),
                        result["committed_source_revision"].as_i64(),
                    ));
                    let mut a = self.gate(s, f).await?;
                    state::current(&mut a, q).await?;
                    let mut ids = Vec::new();
                    for id in result["items"]
                        .as_array()
                        .ok_or(Error::Invalid)?
                        .iter()
                        .filter_map(|v| v["id"].as_str())
                    {
                        if known.len() >= 10 {
                            break;
                        }
                        if let Ok(e) = tools::read(&mut a, q, id, 0).await {
                            ids.push(id.to_string());
                            known.insert(id.into(), e);
                        }
                    }
                    last = json!({"search_ids":ids,"state":if ids.is_empty(){"source_absent"}else{"scoped_search"}});
                    a.commit().await?;
                }
                "read" | "follow" if action.query.is_empty() && action.ids.is_empty() => {
                    let seed = known.get(&action.id).ok_or(Error::NotFound)?.clone();
                    if action.action == "read" && action.relation.is_empty() {
                        let current = tools::read(&mut a, q, &action.id, seed.depth).await?;
                        if current.record.revision != seed.record.revision {
                            return Err(Error::Conflict);
                        }
                        last = json!({"read_id":action.id,"state":"already_shown_in_records"});
                    } else if action.action == "follow" {
                        if counts.hops >= 2 {
                            return Err(Error::Invalid);
                        }
                        counts.hops += 1;
                        let found = tools::follow(&mut a, q, &seed, &action.relation).await?;
                        let mut edges = Vec::new();
                        for (e, edge) in found {
                            if known.len() >= 10 && !known.contains_key(&e.record.id) {
                                return Err(Error::Invalid);
                            }
                            edges.push(edge);
                            known.entry(e.record.id.clone()).or_insert(e);
                        }
                        last = json!({"edges":edges,"state":if edges.is_empty(){"source_absent_or_unsupported_relation"}else{"stored_source_assertions_not_independent_authority"}});
                    } else {
                        return Err(Error::Invalid);
                    }
                    a.commit().await?;
                }
                "finish"
                    if action.query.is_empty()
                        && action.id.is_empty()
                        && action.relation.is_empty() =>
                {
                    if action.ids.is_empty() {
                        return Err(Error::Invalid);
                    }
                    // Include all observed evidence, including conflicting authorities and
                    // intermediate reasons; the model cannot omit a qualification.
                    if action.ids.iter().any(|id| !known.contains_key(id)) {
                        return Err(Error::NotFound);
                    }
                    let mut out = Contribution {
                        status: "completed".into(),
                        ..Default::default()
                    };
                    for e in known.values() {
                        let current = tools::read(&mut a, q, &e.record.id, e.depth).await?;
                        if current.record.revision != e.record.revision {
                            return Err(Error::Conflict);
                        }
                        out.candidates.push(tools::candidate(&current));
                        out.sources.extend(current.sources);
                    }
                    a.commit().await?;
                    return Ok(out);
                }
                "abstain"
                    if action.query.is_empty()
                        && action.id.is_empty()
                        && action.relation.is_empty()
                        && action.ids.is_empty() =>
                {
                    return Ok(Contribution {
                        status: "abstained".into(),
                        ..Default::default()
                    });
                }
                _ => return Err(Error::Invalid),
            }
        }
        Err(Error::Unavailable)
    }
}
