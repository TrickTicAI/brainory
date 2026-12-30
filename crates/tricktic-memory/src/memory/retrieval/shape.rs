use super::*;
mod hook;
pub(in crate::memory) mod text;
impl Retrieval {
    pub(super) async fn deliver(
        &self,
        mut a: Access,
        q: &Recall,
        mut result: SelectionResult,
        hit: bool,
        hook: bool,
        purpose: Purpose,
    ) -> Result<Value> {
        timing::checkpoint(timing::Stage::Delivery).await;
        if result.snapshot.source_revision != a.snapshot || result.snapshot.policy != a.fence {
            return Err(Error::Conflict);
        }
        let mut remaining = q
            .budget
            .max_chars
            .unwrap_or(if q.budget.max_tokens.is_some() {
                40000
            } else {
                8000
            })
            .min(
                q.budget
                    .max_tokens
                    .map(|n| n.saturating_mul(4))
                    .unwrap_or(40000),
            )
            .min(40000);
        let limit = q.budget.max_items.unwrap_or(if hook { 100 } else { 8 });
        let total_budget = remaining;
        let receipt = memory_protocol::Uuid::new_v4();
        let standing = if hook
            && matches!(purpose, Purpose::Recall)
            && (!crate::memory::quality::causal_ab::suppress(&mut a, q.session_id).await?
                || crate::memory::quality::causal_ab::policy::standing_allowed(
                    &mut a,
                    q.session_id,
                )
                .await?)
        {
            Some(
                crate::memory::context::standing::contribute(
                    &mut a,
                    q,
                    receipt,
                    remaining / 2,
                    limit / 2,
                )
                .await?,
            )
        } else {
            None
        };
        if let Some(brief) = &standing {
            // Beyond its half of this request, the brief draws on the owner's
            // policy allowance, not on the task context's half (EX-151).
            remaining = remaining.saturating_sub(brief.bytes.min(remaining / 2));
        }
        let mut items = Vec::new();
        let mut compact = std::collections::HashMap::new();
        let mut excerpt_ids = Vec::new();
        let mut deliberate_scores = std::collections::HashMap::new();
        let mut omissions = Vec::new();
        let mut graph_ids = Vec::new();
        let mut deferred = Vec::new();
        timing::checkpoint(timing::Stage::DeliveryHydration).await;
        let ids = result
            .selected
            .iter()
            .filter(|s| !s.candidate)
            .map(|s| s.id.as_str())
            .collect::<Vec<_>>();
        let omitted = result
            .omitted
            .iter()
            .map(|s| s.id.as_str())
            .collect::<Vec<_>>();
        let batch = super::hydration::Batch::with_omitted(&mut a, &ids, &omitted).await?;
        for s in &result.selected {
            if standing.as_ref().is_some_and(|b| b.exclude.contains(&s.id)) {
                continue;
            }
            timing::checkpoint(timing::Stage::DeliveryHydration).await;
            // Hydrate only current authorized source versions, including cache hits.
            let version = if s.candidate {
                let c = a.candidate(&s.id).await?;
                if c.revision != s.revision
                    || !super::low_tier::eligible(&c, q, &a.scope)
                    || !super::low_tier::admitted(&mut a, &c).await?
                {
                    return Err(Error::Conflict);
                }
                let mut record = c.proposal.record;
                record.id = c.id;
                record.review_status = c.status;
                Version {
                    record,
                    sources: c.proposal.sources,
                    recorded_until: None,
                    successor_id: None,
                }
            } else {
                let row = batch.stored(&s.id)?;
                if row.revision != s.revision {
                    return Err(Error::Conflict);
                }
                let record: Record = serde_json::from_value(row.payload.clone())?;
                a.authorize_record(&record)?;
                let at = q
                    .valid_at
                    .as_deref()
                    .or(q.as_of.as_deref())
                    .map(timestamp)
                    .transpose()?
                    .unwrap_or_else(timing::now);
                if !domain::policy::recallable(&record, &selection(q, &a.scope), at) {
                    return Err(Error::Conflict);
                }
                batch.hydrate(&mut a, row).await?
            };
            if standing.as_ref().is_some_and(|b| b.active())
                && version
                    .record
                    .extensions
                    .contains_key(memory_protocol::memory::standing::FIELD)
            {
                continue; // Designated rows cannot bypass the standing conflict/budget gate.
            }
            if hook && automatic::duplicate(&version.record, &q.instruction_fingerprints) {
                omissions.push(json!({"id":s.id,"revision":s.revision,"reason":"loaded_instruction_duplicate"}));
                continue;
            }
            if items.len() >= limit.saturating_sub(standing.as_ref().map_or(0, |b| b.items.len()))
                || remaining == 0
            {
                omissions.push(json!({"id":s.id,"revision":s.revision,"reason":"budget"}));
                continue;
            }
            let mut item = wire_item(&version, s, q.include_content);
            let automatic_score = json!(automatic::score(
                &q.query,
                &format!(
                    "{} {} {}",
                    version.record.title, version.record.summary, version.record.content
                )
            ));
            if matches!(version.record.kind.as_str(), "pointer" | "procedural") {
                let details = crate::memory::operational::details(&mut a, &version.record).await?;
                if details["recallable"] != true {
                    return Err(Error::Conflict);
                }
                item["operational"] = details;
            }
            if hook {
                // EX-203: rendered from the untrimmed record, so a lesson is
                // never cut inside a word; its content draws on the budget.
                let excerpt = q.chooser_excerpt
                    && !s.candidate
                    && a.scope.scope_type == "project"
                    && result
                        .automatic_gate
                        .as_ref()
                        .is_some_and(|g| g["chooser"]["state"] == "chosen");
                if hook::render(
                    &mut item,
                    &a.scope.scope_type,
                    (!s.candidate).then_some(version.record.content.as_str()),
                    &mut remaining,
                ) && excerpt
                {
                    excerpt_ids.push(s.id.as_str());
                }
                if !s.candidate {
                    if let Some(line) = item["injection_text"]
                        .as_str()
                        .and_then(|line| text::compact_correction(&version.record, line))
                    {
                        compact.insert(s.id.as_str(), line);
                    }
                }
                if result
                    .automatic_gate
                    .as_ref()
                    .is_some_and(|g| g["reranker"] == "failed")
                {
                    // EX-203: admitted by similarity alone; the client keeps
                    // at most `automatic::FALLBACK_ITEMS` across its lookups.
                    item["admission"] = json!(automatic::FALLBACK_RULE);
                }
            }
            // Bound every copied string, including source metadata/provenance.
            // EX-200: an item's own text first; its sources' notes wait (below).
            trim_own(&mut item, &mut remaining);
            deferred.push(items.len());
            if !s.candidate && !hook {
                graph_ids.push((items.len(), s.id.clone()));
            }
            timing::checkpoint(timing::Stage::Delivery).await;
            // Calibration identities describe the original observation and must
            // not be truncated by the text budget.
            item["automatic_score"] = automatic_score;
            item["automatic_score_space"] = automatic::score_space(&result.snapshot.model_space);
            item["rank"] = json!(items.len() + 1);
            item["historical_workspace"] = json!(
                matches!(&version.record.applicability,Applicability::Workspace{observation} if q.observation_id!=Some(observation.id))
            );
            if let Some(score) = s.rerank {
                deliberate_scores.insert(
                    s.id.clone(),
                    score * rank::confidence_weight(&version.record),
                );
            }
            items.push(item);
        }
        // EX-200: source notes (excerpts and evidence notes) from what every
        // item's own text left, in delivery order. Charged per item before, a
        // re-saved memory's long evidence notes used up an asked lookup's
        // budget after two items, so the project leg returned two of its five
        // places and dropped the memory the reranker scored best.
        for index in deferred {
            trim_sources(&mut items[index], &mut remaining);
        }
        // EX-200: graph context only from what every item's own text left.
        // Attached per item before, it spent an asked lookup's budget on the
        // first items' graphs, and a later item, often the one the reranker
        // scored best, came back cut (27 November 2026 copy).
        let mut graphs = std::collections::HashMap::new();
        if remaining > 0 && !graph_ids.is_empty() {
            timing::checkpoint(timing::Stage::DeliveryGraph).await;
            let ids: Vec<&str> = graph_ids.iter().map(|(_, id)| id.as_str()).collect();
            graphs = crate::memory::graph::recall_contexts(
                &mut a,
                &ids,
                q.workspace_id,
                q.observation_id,
            )
            .await?;
        }
        for (index, id) in graph_ids {
            if remaining == 0 {
                break;
            }
            let graph = graphs.get(&id).cloned().ok_or(Error::NotFound)?;
            if graph_fits(&graph, &mut remaining)? {
                items[index]["graph"] = graph;
            }
        }
        // Apply ordering after deterministic item/text/graph budgets, so a
        // timeout cannot change which memories or how much of them is returned.
        // A configured JEV selector retains control of its own order.
        if !hook && result.jev.is_none() {
            super::deliberate::order(&mut items, &deliberate_scores);
        }
        timing::checkpoint(timing::Stage::DeliveryOmissions).await;
        for s in &result.omitted {
            let row = batch.stored(&s.id)?;
            let r: Record = serde_json::from_value(row.payload)?;
            a.authorize_record(&r)?;
            if let Applicability::BusinessContext { scope } = &r.applicability {
                a.business_source(scope).await?;
            }
            if domain::policy::applicable(&r, &selection(q, &a.scope)) {
                omissions.push(
                    json!({"id":s.id,"revision":s.revision,"reason":"below_relevance_threshold"}),
                );
            }
        }
        let mut conflicts = Vec::new();
        for (i, a) in items.iter().enumerate() {
            for b in items.iter().skip(i + 1) {
                if conflicts.len() < 100
                    && !a["entity_id"].is_null()
                    && a["entity_id"] == b["entity_id"]
                    && a["attribute_key"] == b["attribute_key"]
                    && a["id"] != b["id"]
                {
                    conflicts.push(json!({"alternatives":[a["id"],b["id"]],"reason":"multiple_authorized_claims"}));
                }
            }
        }
        if let Some(brief) = &standing {
            items.extend(brief.items.clone());
        }
        for item in &mut items {
            item["recall_id"] = json!(receipt);
        }
        if standing.as_ref().is_some_and(|b| b.active()) {
            // Reserve the installed client's normal-context heading too.
            let mut room = total_budget
                .saturating_sub(
                    standing
                        .as_ref()
                        .map_or(0, |b| b.bytes.min(total_budget / 2)),
                )
                .saturating_sub(128);
            items.retain(|item| {
                if item.get("standing").is_some() {
                    return true;
                }
                let bytes = item["injection_text"].as_str().map_or(0, |t| t.len() + 1);
                if bytes > room {
                    omissions.push(
                        json!({"id":item["id"],"revision":item["revision"],"reason":"budget"}),
                    );
                    false
                } else {
                    room -= bytes;
                    true
                }
            });
        }
        // Budget the original lines. A shorter early line must not admit
        // a previously skipped item at the expense of a later selection.
        for item in items.iter_mut().filter(|i| i.get("standing").is_none()) {
            if let Some(line) = item["id"].as_str().and_then(|id| compact.remove(id)) {
                item["injection_text"] = Value::String(line);
            }
        }
        let ids: Vec<_> = items
            .iter()
            .filter(|i| i["record_kind"] == "item")
            .map(|i| i["id"].clone())
            .collect();
        let candidate_ids: Vec<_> = items
            .iter()
            .filter(|i| i["record_kind"] == "candidate")
            .map(|i| i["id"].clone())
            .collect();
        let empty = items.is_empty();
        let injection_bytes: usize = items
            .iter()
            .filter(|i| i.get("standing").is_none())
            .filter_map(|i| i["injection_text"].as_str())
            .map(|s| s.len() + 1)
            .sum::<usize>()
            + standing.as_ref().map_or(0, |b| b.bytes);
        let refs: Vec<_> = items
            .iter()
            .map(|i| {
                if hook {
                    json!({"id":i["id"],"revision":i["revision"],"section": if i.get("standing").is_some() {"standing"} else {"task"}})
                } else {
                    json!({"id":i["id"],"revision":i["revision"]})
                }
            })
            .collect();
        timing::checkpoint(timing::Stage::DeliveryReceipt).await;
        if !matches!(purpose, Purpose::Evaluation) {
            sqlx::query("INSERT INTO memory_retrieval_receipts(id,binding_id,actor_id,purpose,source_revision,selection) VALUES($1,$2,$3,$4,$5,$6)").bind(receipt).bind(a.scope.binding_id).bind(a.scope.actor_id).bind(purpose.label()).bind(a.snapshot).bind(json!(refs)).execute(&mut *a.tx).await?;
        }
        if let Some(report) = result.jev.as_mut() {
            report.preserved_empty = empty;
            report.remaining_chars = remaining;
            report.remaining_items = limit.saturating_sub(items.len());
            for contribution in &mut report.contributions {
                if let Some(item) = items
                    .iter()
                    .find(|i| i["id"] == contribution.id && i["revision"] == contribution.revision)
                {
                    contribution.delivered = true;
                    contribution.citation_ids = item["sources"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|s| s["id"].as_str().map(str::to_owned))
                        .collect();
                }
            }
            if empty {
                report.escalation.push("empty_result_preserved".into());
            }
            if report.missingness.unseen_candidates > 0 || report.missingness.oversized > 0 {
                report.escalation.push("candidate_budget_incomplete".into());
            }
        }
        let mut snapshot = json!(result.snapshot);
        snapshot["delivery_accounting"] = json!({"version":"standing-task/v2",
            "standing_only":q.standing_only,
            "standing_items":items.iter().filter(|i| i.get("standing").is_some()).count(),
            "task_items":items.iter().filter(|i| i.get("standing").is_none()).count()});
        if let Some(searched) = result.searched {
            snapshot["searched_source_revision"] = json!(searched);
        }
        if let Some(brief) = &standing {
            snapshot["standing_brief"] = json!({"version":brief.metadata["version"],
                "state":brief.metadata["state"],"failure":brief.metadata["failure"],
                "policy_revision":brief.metadata["policy_revision"],"used_bytes":brief.bytes,
                "omission_count":brief.metadata["omissions"].as_array().map_or(0, Vec::len)});
        }
        if let Some(report) = &result.jev {
            snapshot["jev_selector"] = json!(report);
        }
        if let Some(mut gate) = result.automatic_gate.clone() {
            if q.chooser_excerpt && gate["chooser"]["state"] == "chosen" {
                gate["chooser"]["excerpt_lines"] = json!(ids
                    .iter()
                    .filter(|id| id.as_str().is_some_and(|id| excerpt_ids.contains(&id)))
                    .count());
            }
            gate["duplicate_suppression"] = json!(omissions
                .iter()
                .filter(|v| v["reason"] == "loaded_instruction_duplicate")
                .count());
            gate["budget_omissions"] =
                json!(omissions.iter().filter(|v| v["reason"] == "budget").count());
            snapshot["automatic_gate"] = gate;
        }
        if let Some(evidence) = result.deliberate_evidence.clone() {
            snapshot["deliberate_evidence"] = evidence;
        }
        if !matches!(purpose, Purpose::Evaluation) {
            diagnostics::retain(&mut a, q, hook, purpose, receipt, &mut snapshot).await?;
            // Measurement tickets must not enter retained replay requests.
            let mut retained_query = q.clone();
            retained_query.composition = None;
            crate::memory::feedback::receipt(
                &mut a,
                receipt,
                &retained_query,
                purpose,
                hook,
                &snapshot,
            )
            .await?;
            if let Some(report) = &result.jev {
                sqlx::query("UPDATE memory_retrieval_receipts SET snapshot=coalesce(snapshot,'{}'::jsonb)||jsonb_build_object('jev_selector',$2::jsonb) WHERE id=$1")
                    .bind(receipt).bind(json!(report)).execute(&mut *a.tx).await?;
            }
            // A new receipt has no composition yet, so none stays none.
            let composition = if matches!(purpose, Purpose::Recall) {
                Self::attach_event(&mut a, q, hook).await?
            } else {
                None
            };
            // Numeric delivery accounting is independent of learning consent;
            // no query, standing text, item identity or policy snapshot is retained here.
            sqlx::query("UPDATE memory_retrieval_receipts SET rerank_timeout=$2,delivery_accounting=$3,composition_id=$4 WHERE id=$1")
                .bind(receipt)
                .bind(
                    result.degradation.as_ref().is_some_and(|v| {
                        v["stage"] == "rerank" && v["reason"] == "latency_budget_exceeded"
                    }) || result
                        .reranking
                        .as_ref()
                        .and_then(|v| v["attempts"].as_array())
                        .is_some_and(|attempts| {
                            attempts.iter().any(|v| v["failure"]["class"] == "timeout")
                        }),
                )
                .bind(&snapshot["delivery_accounting"])
                .bind(composition)
                .execute(&mut *a.tx)
                .await?;
            if hook {
                sqlx::query("UPDATE memory_retrieval_receipts SET injection_bytes=$2,injection_policy=$3,automatic_skip_reason=$4,automatic_event_id=$5,automatic_trigger=$6 WHERE id=$1")
                .bind(receipt).bind(injection_bytes as i64).bind(automatic::POLICY).bind(automatic::skip_reason(q, hook)).bind(q.automatic_event_id)
                .bind(automatic::trigger(q, hook)).execute(&mut *a.tx).await?;
            }
            // Numeric learning observations only. The receipt gate has already decided
            // whether this recall can teach; no query or item text is duplicated here.
            let score_space = automatic::retrieval_space(
                &result.snapshot.model_space,
                result.semantic,
                if hook {
                    result.reranking.as_ref()
                } else {
                    None
                },
            );
            let mut scored: Vec<_> = items.iter().filter(|i| i.get("standing").is_none()).map(|i|
            if i["record_kind"] == "item" {json!({"id":i["id"],"revision":i["revision"],"relevance_score":i["relevance_score"],"score_space":score_space,"automatic_score":i["automatic_score"],"automatic_score_space":i["automatic_score_space"]})} else {json!({"id":i["id"],"revision":i["revision"]})}).collect();
            if hook {
                for row in &mut scored {
                    row["section"] = json!("task");
                }
            }
            sqlx::query(
            "UPDATE memory_retrieval_receipts SET selection=$2 WHERE id=$1 AND learning_allowed",
        )
        .bind(receipt)
        .bind(json!(scored.into_iter().chain(items.iter().filter(|i| i.get("standing").is_some()).map(|i| json!({"id":i["id"],"revision":i["revision"],"section":"standing"}))).collect::<Vec<_>>()))
        .execute(&mut *a.tx)
        .await?;
        }
        let mut body = json!({"interface":"metrix.memory.mcp.v1","recall_id":receipt,"event_id":receipt,"query":q.query,"data_policy":DATA_POLICY,
            "retriever":if result.semantic{"postgres_pgvector_hybrid_v1"}else{"postgres_lexical_degraded_v1"},
            "selection_backend":"owned_postgres_exact_cosine","retriever_mode":if result.semantic{"semantic"}else{"lexical_hash"},"semantic_available":result.semantic,
            "jev_selector":result.jev,"degraded":result.degradation.is_some(),"degradation":result.degradation,"reranking":result.reranking,"latency_profile":if hook{"hook_injection"}else{"interactive"},
            "automatic_policy":hook.then_some(automatic::POLICY),"cache_hit":hit,"budget":q.budget,"scopes":[{"type":a.scope.scope_type,"id":a.scope.upstream_project_id}],
            "automatic_trigger_policy":hook.then_some(automatic::TRIGGER_POLICY),
            "allowed_sensitivities":a.scope.sensitivities,"memory_item_ids":ids,"memory_candidate_ids":candidate_ids,"items":items,
            "empty_reason":if empty {Some("no_matching_active_memory")} else {None},"snapshot":result.snapshot,
            "committed_source_revision":a.snapshot,
            "standing_brief":standing.as_ref().map(|b| &b.metadata),
            "omissions":omissions,"conflicts":conflicts,"purpose":purpose.label(),"retrieval_only":true});
        if let Some(searched) = result.searched {
            body["searched_source_revision"] = json!(searched);
        }
        timing::checkpoint(timing::Stage::Delivery).await;
        a.commit().await?;
        Ok(body)
    }
}
pub(super) fn wire_item(v: &Version, s: &Ranked, content: bool) -> Value {
    let r = &v.record;
    // EX-164: saves stored without a title read as their first sentence.
    // Display only; the stored record and its history are unchanged.
    let title = if r.title == crate::memory::candidates::tools::UNTITLED {
        crate::memory::candidates::tools::title_from(&r.content)
    } else {
        r.title.clone()
    };
    json!({"id":r.id,"record_kind":if s.candidate{"candidate"}else{"item"},"kind":r.kind,"scope":{"type":r.scope_type,"id":r.scope_id},
        "title":title,"summary":r.summary,"content":if content{Some(&r.content)}else{None},
        "confidence":r.confidence,"sensitivity":r.sensitivity,"trust_tier":r.trust_tier,"source_authority":r.source_authority,
        "instruction_risk":r.instruction_risk,"review_status":r.review_status,"requires_confirmation":s.candidate,
        "entity_id":r.entity_id,"attribute_key":r.attribute_key,"rank":1,"relevance_score":s.score,"semantic_similarity_score":s.semantic,"rerank_score":s.rerank,
        "tags":r.tags,"sources":v.sources.iter().filter(|s|s.metadata["revoked"]!=true && s.metadata["deleted"]!=true).map(|s|json!({"id":s.id,"type":s.source_type,"source_id":s.source_id,"excerpt_ref":s.excerpt_ref,"evidence_note":s.evidence_note})).collect::<Vec<_>>(),
        "updated_at":r.recorded_from,"revision":r.revision,"applicability":r.applicability,"data_policy":DATA_POLICY})
}
fn trim_strings(value: &mut Value, remaining: &mut usize) {
    // Identity and policy strings must never be truncated into another identity.
    // Only content-bearing fields consume the source-compatible character budget.
    if let Some(o) = value.as_object_mut() {
        for key in [
            "title",
            "summary",
            "content",
            "excerpt_ref",
            "evidence_note",
        ] {
            if let Some(Value::String(s)) = o.get_mut(key) {
                let n = s.chars().count().min(*remaining);
                *s = s.chars().take(n).collect();
                *remaining -= n;
            }
        }
        if let Some(Value::Array(sources)) = o.get_mut("sources") {
            for s in sources {
                trim_strings(s, remaining);
            }
        }
        o.remove("tags"); // Unbounded arbitrary metadata is never a budget bypass.
    }
}

/// An item's own strings, leaving its sources for `trim_sources`.
fn trim_own(item: &mut Value, remaining: &mut usize) {
    let sources = item.get_mut("sources").map(Value::take);
    trim_strings(item, remaining);
    if let Some(sources) = sources {
        item["sources"] = sources;
    }
}

/// The strings of an item's sources (excerpts, evidence notes).
fn trim_sources(item: &mut Value, remaining: &mut usize) {
    if let Some(Value::Array(sources)) = item.get_mut("sources") {
        for source in sources {
            trim_strings(source, remaining);
        }
    }
}

/// A non-empty graph context is attached only whole, from the text budget.
fn graph_fits(graph: &Value, remaining: &mut usize) -> Result<bool> {
    let size = serde_json::to_string(graph)?.chars().count();
    if graph["entities"].as_array().is_some_and(|v| !v.is_empty()) && size <= *remaining {
        *remaining -= size;
        return Ok(true);
    }
    Ok(false)
}

#[cfg(test)]
mod budget_tests {
    use super::*;

    #[test]
    fn every_item_text_is_charged_before_any_source_note() {
        let item = |n: usize| {
            json!({"title":"t","summary":"","content":"x".repeat(n),
                "sources":[{"id":"s","excerpt_ref":"e".repeat(400),"evidence_note":"n".repeat(400),"tags":["x"]}]})
        };
        let mut items = [item(100), item(100), item(100)];
        let mut remaining = 700;
        for i in items.iter_mut() {
            trim_own(i, &mut remaining);
        }
        assert_eq!(
            remaining,
            700 - 3 * 101,
            "three items' own text, no notes yet"
        );
        for i in items.iter_mut() {
            trim_sources(i, &mut remaining);
        }
        assert_eq!(remaining, 0);
        let notes = |i: &Value| {
            let s = &i["sources"][0];
            s["excerpt_ref"].as_str().unwrap().len() + s["evidence_note"].as_str().unwrap().len()
        };
        assert_eq!(
            notes(&items[0]),
            397,
            "the first item's notes take what is left"
        );
        assert_eq!(notes(&items[2]), 0);
        assert!(items.iter().all(|i| i["sources"][0].get("tags").is_none()));
        assert!(items.iter().all(|i| i["sources"][0]["id"] == "s"));
    }

    #[test]
    fn item_text_is_charged_before_any_graph_context() {
        // Two items in delivery order, the first with a large graph context.
        let text = |n: usize| json!({"title":"t","summary":"","content":"x".repeat(n)});
        let graph = json!({"entities":[{"name":"y".repeat(300)}],"links":[]});
        let mut remaining = 700;
        let (mut first, mut second) = (text(200), text(300));
        trim_strings(&mut first, &mut remaining);
        trim_strings(&mut second, &mut remaining);
        assert_eq!(
            second["content"].as_str().unwrap().len(),
            300,
            "the later item keeps its text"
        );
        assert!(
            !graph_fits(&graph, &mut remaining).unwrap(),
            "the graph waits for what is left"
        );
        assert_eq!(remaining, 198);
        let small = json!({"entities":[{"name":"z"}],"links":[]});
        let size = serde_json::to_string(&small).unwrap().len();
        assert!(graph_fits(&small, &mut remaining).unwrap());
        assert_eq!(remaining, 198 - size);
        let empty = json!({"entities":[],"links":[]});
        assert!(
            !graph_fits(&empty, &mut remaining).unwrap(),
            "an empty graph is never attached"
        );
    }
}
