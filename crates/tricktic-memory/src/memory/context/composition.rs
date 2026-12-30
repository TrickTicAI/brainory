use super::kept::Kept;
use super::reference::reference_input;
use super::*;
use hmac::{Hmac, Mac};
use memory_protocol::memory::retrieval::{Budget, Recall};
use sha2::Sha256;
impl Context {
    pub async fn compose(
        &self,
        s: &Scope,
        f: &Fence,
        key: &str,
        q: ComposeRequest,
    ) -> Result<TaskContextPack> {
        self.compose_with_transport_gate(s, f, key, q, false, &mut None)
            .await
    }

    #[cfg(test)]
    pub(super) async fn compose_for_transport(
        &self,
        s: &Scope,
        f: &Fence,
        key: &str,
        q: ComposeRequest,
    ) -> Result<TaskContextPack> {
        self.compose_kept(s, f, key, q, &mut None).await
    }

    /// `kept` tells the reply's own gate what the new pack rests on.
    pub(super) async fn compose_kept(
        &self,
        s: &Scope,
        f: &Fence,
        key: &str,
        q: ComposeRequest,
        kept: &mut Option<Kept>,
    ) -> Result<TaskContextPack> {
        self.compose_with_transport_gate(s, f, key, q, true, kept)
            .await
    }

    async fn compose_with_transport_gate(
        &self,
        s: &Scope,
        f: &Fence,
        key: &str,
        q: ComposeRequest,
        defer_reply: bool,
        kept: &mut Option<Kept>,
    ) -> Result<TaskContextPack> {
        integrated::validate(&q)?;
        if q.recall_composition.is_some() {
            // One total deadline; never repeat dispatched stages after conflict.
            // A corpus write during compose is retried once only when no JEV
            // call ran; the bounded stage deduplicates its own claim (EX-150).
            return tokio::time::timeout(
                std::time::Duration::from_millis(integrated::TOTAL_MS),
                Box::pin(async {
                    let mut retry = false;
                    let first = self
                        .compose_once(s, f, key, q.clone(), &mut retry, defer_reply, kept)
                        .await;
                    if retry && matches!(first, Err(Error::Conflict)) {
                        self.compose_once(s, f, key, q, &mut false, defer_reply, kept)
                            .await
                    } else {
                        first
                    }
                }),
            )
            .await
            .unwrap_or(Err(Error::Unavailable));
        }
        let first =
            Box::pin(self.compose_once(s, f, key, q.clone(), &mut false, defer_reply, kept)).await;
        if matches!(first, Err(Error::Conflict)) {
            Box::pin(self.compose_once(s, f, key, q, &mut false, defer_reply, kept)).await
        } else {
            first
        }
    }
    #[allow(clippy::too_many_arguments)]
    async fn compose_once(
        &self,
        s: &Scope,
        f: &Fence,
        key: &str,
        mut q: ComposeRequest,
        retry: &mut bool,
        defer_reply: bool,
        kept: &mut Option<Kept>,
    ) -> Result<TaskContextPack> {
        *kept = None;
        let started = tokio::time::Instant::now();
        // Legacy omitted repository maps explicitly to the authenticated binding.
        if q.repository.is_empty() {
            q.repository = s.upstream_project_id.clone();
        }
        if key.is_empty()
            || key.len() > 128
            || key
                .bytes()
                .any(|c| !c.is_ascii_alphanumeric() && !b"-_.:".contains(&c))
            || q.repository != s.upstream_project_id
            || q.max_tokens == 0
            || q.max_tokens > 16000
            || q.source_id.is_some() != q.observation_id.is_some()
            || q.allowed_sensitivities
                .iter()
                .any(|v| !s.sensitivities.contains(v))
            || q.include_historical_workspaces
                && s.actor_kind != memory_protocol::memory::ActorKind::Owner
            || serde_json::to_vec(&q)?.len() > 16000
            || crate::memory::domain::raw_secret_signal(&serde_json::to_string(&q)?).is_some()
        {
            return Err(Error::Invalid);
        }
        let mut a = self.gate(s, f).await?;
        crate::memory::clients::recall_policy::authorize_composition(&mut a, &q).await?;
        // Automatic task packs never run direct/JEV/research for a holdout.
        // Updated hooks use the separate standing-only recall instead.
        if q.automatic && crate::memory::quality::causal_ab::suppress(&mut a, q.session_id).await? {
            a.commit().await?; // Persist assignment even for a refused automatic pack.
            return Err(Error::Denied);
        }
        bounded::state::observe(&mut a, &q).await?;
        let mut mac =
            Hmac::<Sha256>::new_from_slice(a.secret.as_bytes()).map_err(|_| Error::Invalid)?;
        mac.update(&serde_json::to_vec(&q)?);
        let digest = hex::encode(mac.finalize().into_bytes());
        if let Some(pack) = sources::replay_pack(&mut a, key, &digest).await? {
            a.commit().await?;
            return Ok(pack);
        }
        let snapshot = a.snapshot;
        let mut refs = vec![];
        let mut session = q.session_id;
        let observation = if let (Some(source), Some(o)) = (q.source_id, q.observation_id) {
            if !q.allowed_sensitivities.is_empty()
                && !q.allowed_sensitivities.iter().any(|v| v == "normal")
            {
                return Err(Error::NotFound);
            }
            let (o, r, attested_session) = sources::workspace(&mut a, source, o).await?;
            if session.is_some() && attested_session.is_some() && session != attested_session {
                return Err(Error::Invalid);
            }
            session = session.or(attested_session);
            refs.push(r);
            Some(o)
        } else {
            None
        };
        let adapter = adapters::resolve(&mut a, &q.subject, &q.allowed_sensitivities).await?;
        if matches!(q.subject, TaskContextSubject::Task { .. }) && adapter.is_none() {
            return Err(Error::Unavailable);
        }
        let mut query = q.subject.retrieval_text();
        let mut legacy = vec![];
        let mut history = vec![];
        let adapted = adapter.as_ref().map(|(_, r)| r.clone());
        if let Some((v, r)) = adapter {
            query = v.query;
            legacy = v.external_references;
            history = v.history;
            q.subject.path_hints_mut().extend(v.paths);
            refs.push(r);
        }
        let reference::ReferenceInput {
            published,
            snapshot: reference_snapshot,
            source: reference_source,
            mut candidates,
            edges,
            indexed_commits,
            observed_commits,
        } = reference_input(&mut a, &q, observation.as_ref()).await?;
        if let Some(r) = reference_source {
            refs.push(r);
        }
        if let TaskContextSubject::BoardUnit { unit_id, .. } = &q.subject {
            let board = candidates.iter().find(|r| {
                r.source_kind == ReferenceCandidateKind::BoardUnit
                    && r.metadata["unit_id"] == *unit_id
            });
            if let Some(board) = board {
                query = format!("{} {}", board.title, board.summary);
            } else if history.is_empty() {
                return Err(Error::Unavailable);
            }
        }
        candidates.append(&mut history);
        a.commit().await?;
        kept::point("recall").await;
        let mut rests_on = None;
        // Only a plain briefing: a recall compares neither standing rules nor what
        // a researcher finds, by a search or by following a relation.
        let plain = q.recall_composition.is_none() && q.bounded_recall.is_none();
        let mut recall = self
            .retrieval
            .recall_kept(
                s,
                f,
                Recall {
                    session_id: session,
                    query_source: integrated::query_source(&q),
                    instruction_fingerprints: q
                        .recall_composition
                        .as_ref()
                        .map(|c| c.instruction_fingerprints.clone())
                        .unwrap_or_default(),
                    query: query.chars().take(4000).collect(),
                    budget: Budget {
                        max_items: Some(30),
                        max_chars: Some(q.recall_composition.as_ref().map_or(20000, |c| {
                            c.max_bytes.min(q.max_tokens as usize).saturating_sub(128)
                        })),
                        max_tokens: Some(
                            q.recall_composition
                                .as_ref()
                                .map_or(6000, |_| q.max_tokens as usize),
                        ),
                        relevance_threshold: Some(0.55),
                    },
                    workspace_id: observation.as_ref().map(|o| o.workspace_id),
                    observation_id: q.observation_id,
                    include_historical_workspaces: q.include_historical_workspaces,
                    as_of: q.as_of.clone(),
                    allowed_sensitivities: q.allowed_sensitivities.clone(),
                    defer_standing_commit: true,
                    ..Default::default()
                },
                q.recall_composition.is_some(),
                plain.then_some(&mut rests_on),
            )
            .await?;
        let direct_ms = started.elapsed().as_millis() as u64;
        let allowance = q.recall_composition.as_ref().map(|_| {
            std::time::Duration::from_millis(
                integrated::TOTAL_MS
                    .saturating_sub(direct_ms)
                    .saturating_sub(integrated::RESERVE_MS),
            )
        });
        let bounded = if integrated::prepare_rulebook(&q, &mut recall) {
            bounded::Contribution {
                status: "project_rulebook".into(),
                ..Default::default()
            }
        } else {
            self.bounded_contribution(s, f, &q, &query, &recall, allowance)
                .await?
        };
        kept::point("pack").await;
        let mut a = self.gate(s, f).await?;
        // Automatic task packs never run direct/JEV/research for a holdout.
        // Updated hooks use the separate standing-only recall instead.
        if q.automatic && crate::memory::quality::causal_ab::suppress(&mut a, q.session_id).await? {
            a.commit().await?; // Persist assignment even for a refused automatic pack.
            return Err(Error::Denied);
        }
        bounded::state::observe(&mut a, &q).await?;
        // Retrieval holds the binding lock while recording repeat-recall feedback.
        // Accept only this request's own snapshot advances: direct recall's, then
        // each researcher search's in order (EX-158: a search that re-selects a
        // record another session recalled advanced the snapshot and discarded
        // the completed research). Any other change before selection, between
        // stages or after the last commit still invalidates this composition,
        // unless it is a plain briefing and what it rests on is unchanged.
        let mut chained = recall["snapshot"]["source_revision"].as_i64() == Some(snapshot);
        let mut committed = recall["committed_source_revision"].as_i64();
        for (selected, advanced) in &bounded.revisions {
            chained &= *selected == committed;
            committed = *advanced;
        }
        if let Some(recall) = rests_on {
            *kept = Some(Kept {
                request: q.clone(),
                published,
                adapted,
                recall,
            });
        }
        let moved = !chained || committed != Some(a.snapshot);
        let still = match kept.as_mut() {
            Some(kept) if moved => self.still(&mut a, kept).await?,
            _ => false,
        };
        if moved && !still {
            *retry = recall["jev_selector"].is_null();
            return Err(Error::Conflict);
        }
        let pending = recall["standing_brief"]
            .as_object_mut()
            .and_then(|b| b.remove("pending_commit"));
        if q.automatic {
            // Classification only: the pack's recall counts as an automatic
            // offer, not as deliberate use, in the scorecard and A/B inputs.
            let receipt: Uuid = serde_json::from_value(recall["recall_id"].clone())?;
            sqlx::query(
                "UPDATE memory_retrieval_receipts SET hook=true WHERE id=$1 AND binding_id=$2",
            )
            .bind(receipt)
            .bind(s.binding_id)
            .execute(&mut *a.tx)
            .await?;
        }
        // Concurrent same-key composers may both await retrieval. Converge on
        // the first committed exact pack while holding the binding policy lock.
        if let Some(pack) = sources::replay_pack(&mut a, key, &digest).await? {
            *kept = None; // It rests on another recall.
            a.commit().await?;
            return Ok(pack);
        }
        let pending_standing = if defer_reply {
            pending
                .as_ref()
                .map(|pending| -> Result<PendingStanding> {
                    Ok(PendingStanding {
                        session_id: serde_json::from_value(pending["session_id"].clone())?,
                        previous: pending["previous"]
                            .as_str()
                            .ok_or(Error::Invalid)?
                            .to_owned(),
                        digest: recall["standing_brief"]["digest"]
                            .as_str()
                            .ok_or(Error::Invalid)?
                            .to_owned(),
                    })
                })
                .transpose()?
        } else {
            None
        };
        if let Some(pending) = pending.filter(|_| !defer_reply) {
            // The standing brief counts as delivered only with this pack. A
            // concurrent callback that delivered first wins; never deliver twice.
            let session: Uuid = serde_json::from_value(pending["session_id"].clone())?;
            let changed = sqlx::query("UPDATE memory_standing_sessions SET digest=$4,touched_at=clock_timestamp() WHERE binding_id=$1 AND actor_id=$2 AND session_id=$3 AND digest=$5")
                .bind(s.binding_id).bind(s.actor_id).bind(session)
                .bind(recall["standing_brief"]["digest"].as_str().ok_or(Error::Invalid)?)
                .bind(pending["previous"].as_str().ok_or(Error::Invalid)?)
                .execute(&mut *a.tx).await?.rows_affected();
            if changed != 1 {
                return Err(Error::Conflict);
            }
        }
        let mut experiential = vec![];
        let items = recall["items"].as_array_mut().ok_or(Error::Invalid)?;
        let delivered: Vec<&str> = items
            .iter()
            .filter(|item| item["record_kind"] == "item")
            .filter_map(|item| item["id"].as_str())
            .collect();
        let stored = sources::stored(&mut a, &delivered).await?;
        for item in items {
            if item["record_kind"] != "item" {
                continue;
            }
            let id = item["id"].as_str().ok_or(Error::Invalid)?.to_owned();
            let (row, incarnations) = stored.get(&id).ok_or(Error::NotFound)?;
            if incarnations.is_empty() {
                return Err(Error::Unavailable);
            }
            for incarnation in incarnations.iter().copied() {
                refs.push(SourceRef {
                    family: "items".into(),
                    id: id.clone(),
                    revision: row.revision,
                    lineage: row.lineage_id,
                    incarnation,
                });
            }
            if q.recall_composition.is_some()
                && item.get("standing").is_none()
                && item.get("project_rule").is_none()
            {
                let record: crate::memory::domain::Record =
                    serde_json::from_value(row.payload.clone())?;
                item["injection_text"] = if record.content.len() <= 2000 {
                    json!(format!(
                        "- remembered {}",
                        json!({"memory_item_id":id,"revision":row.revision,
                    "content":record.content,"source_authority":record.source_authority,"trust_tier":record.trust_tier,
                    "valid_from":record.valid_from,"valid_until":record.valid_until,"expires_at":record.expires_at,"applicability":record.applicability,
                    "confidence":record.confidence,"instruction_risk":record.instruction_risk,"review_status":record.review_status,"formation":record.metadata["formation"],
                    "recall_id":item["recall_id"]})
                    ))
                } else {
                    Value::Null
                };
            }
            let text = |k: &str| item[k].as_str().unwrap_or("").to_string();
            experiential.push(TaskContextExperientialCandidate {
                memory_item_id: id.clone(),
                record_kind: text("kind"),
                revision: row.revision.to_string(),
                title: text("title"),
                summary: text("summary"),
                confidence: text("confidence"),
                trust_tier: text("trust_tier"),
                source_authority: text("source_authority"),
                instruction_risk: text("instruction_risk"),
                review_status: text("review_status"),
                sensitivity: text("sensitivity"),
                relevance_score: item["relevance_score"].as_f64().unwrap_or(0.0) as f32,
            });
        }
        let integrated = if q.recall_composition.is_some() {
            let mut brief = integrated::finish(
                &q,
                &recall,
                &bounded,
                started.elapsed().as_millis() as u64,
                direct_ms,
            )?;
            if let Some(revision) = recall["task_repo_passages"][0]["revision"].as_str() {
                if crate::memory::retrieval::repository::current_project_revision(&mut a, revision)
                    .await
                {
                    integrated::add_passages(
                        &mut brief,
                        &recall["task_repo_passages"],
                        &s.upstream_project_id,
                    );
                }
            } else if recall["task_repo_passages"]
                .as_array()
                .is_some_and(Vec::is_empty)
            {
                integrated::add_passages(
                    &mut brief,
                    &recall["task_repo_passages"],
                    &s.upstream_project_id,
                );
            }
            Some(brief)
        } else {
            None
        };
        refs.extend(bounded.sources.clone());
        let bounded_ids: std::collections::BTreeSet<_> = bounded
            .candidates
            .iter()
            .map(|v| v.memory_item_id.clone())
            .collect();
        experiential.retain(|v| !bounded_ids.contains(&v.memory_item_id));
        experiential.extend(bounded.candidates);
        sources::validate(&mut a, &refs, &q).await?;
        bounded::state::current(&mut a, &q).await?;
        let id = Uuid::new_v4();
        let mut warnings = vec![format!(
            "Applicability: repository {}; {}.",
            q.repository,
            observation.as_ref().map_or_else(
                || "project context only; workspace unverified".to_string(),
                |o| format!("workspace {} observation {}", o.workspace_id, o.id)
            )
        ), "Reference summaries are source excerpts, not complete instructions; check the anchored revision for qualifications.".into()];
        if recall["semantic_available"] != true {
            warnings.push(
                "Semantic recall is unavailable; scoped lexical and exact retrieval remain active."
                    .into(),
            );
        }
        if observation.is_none() {
            warnings.push(if q.include_historical_workspaces {
                "Workspace identity is unverified; authorized experiments were explicitly included."
                    .into()
            } else {
                "Workspace identity is unverified; experimental context is excluded.".into()
            });
        }
        if !bounded.status.is_empty() {
            warnings.push(format!("Bounded recall: {}. Stored source assertions may conflict; authority is unresolved. Full record excerpts preserve qualifications; missing evidence is not proof of absence.", bounded.status));
        }
        let bounded_receipts: std::collections::BTreeMap<_, _> = bounded_ids
            .iter()
            .map(|id| (id.clone(), bounded.attempt.unwrap().to_string()))
            .collect();
        let mut pack = compose::compose_with_bounded_receipts(
            ComposeTaskContextPack {
                pack_id: format!("ctxpack_{}", id.simple()),
                generated_at: time::OffsetDateTime::now_utc()
                    .format(&time::format_description::well_known::Rfc3339)
                    .map_err(|_| Error::Invalid)?,
                subject: q.subject.clone(),
                repository: q.repository.clone(),
                budget_profile: q.profile,
                max_tokens: q.max_tokens,
                reference_snapshot,
                reference_candidates: candidates,
                reference_edges: edges,
                experiential_state: if experiential.is_empty() {
                    ExperientialRetrievalState::NoMatches
                } else {
                    ExperientialRetrievalState::Complete
                },
                experiential_candidates: experiential,
                warnings,
            },
            Some(recall["recall_id"].as_str().ok_or(Error::Invalid)?),
            &bounded_receipts,
        )
        .map_err(|_| Error::Invalid)?;
        if let Some(mut composition) = integrated {
            composition["policy_revision"] = json!(q
                .recall_composition
                .as_ref()
                .and_then(|c| c.policy_revision));
            // Negotiated clients render this single brief, never the parallel
            // reference/experiential sections. Sources and D5 fences stay intact.
            pack.schema_version = RECALL_COMPOSITION_VERSION.into();
            pack.budget.used_tokens = composition["used_bytes"].as_u64().unwrap_or(0) as u32;
            pack.recall_composition = Some(composition);
        }
        let copy = PackCopy {
            pending_standing,
            pack: pack.clone(),
            request: q.clone(),
            legacy_references: legacy,
            indexed_commits,
            observed_commits,
        };
        // Store the revision this composition verified: after its own direct
        // and researcher feedback advances (checked above), not the starting
        // one, or the transport's reload refuses its own pack (EX-158).
        let mut lineages: Vec<_> = refs.iter().map(|r| r.lineage).collect();
        let mut incarnations: Vec<_> = refs.iter().map(|r| r.incarnation).collect();
        lineages.push(id);
        incarnations.push(id);
        sqlx::query("INSERT INTO memory_context_packs(id,pack_id,binding_id,actor_id,request_key,request_mac,scope,fence,source_revision,source_id,observation_id,sources,lineages,incarnations,payload,retrieval_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)")
            .bind(id).bind(&pack.pack_id).bind(s.binding_id).bind(s.actor_id).bind(key).bind(digest).bind(json!(s)).bind(json!(f)).bind(a.snapshot).bind(q.source_id).bind(q.observation_id).bind(json!(refs)).bind(lineages).bind(incarnations).bind(json!(copy)).bind(recall["recall_id"].as_str().and_then(|s|s.parse::<Uuid>().ok())).execute(&mut *a.tx).await?;
        a.commit().await?;
        Ok(pack)
    }
}
